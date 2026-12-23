//! Unix DEC theme reports must be separated before key decoding. A single reader
//! owns stdin, including during prompts. Bracketed paste payloads stay opaque until the closing delimiter.
use super::*;
use std::collections::VecDeque;
use tokio::{
    io::unix::AsyncFd,
    signal::unix::{Signal, SignalKind, signal},
};

pub(super) struct Events {
    input: AsyncFd<std::os::fd::OwnedFd>,
    resize: Signal,
    bytes: VecDeque<u8>,
    pending: Vec<u8>,
    escape: Option<tokio::time::Instant>,
}
impl Events {
    pub fn new() -> io::Result<Self> {
        use std::os::fd::AsFd;
        let input = io::stdin().as_fd().try_clone_to_owned()?;
        // SAFETY: AsyncFd exclusively owns this duplicate. OwnedFd keeps its descriptor
        // valid and unchanged until the registration is dropped.
        let input = unsafe { AsyncFd::register(input) }.map_err(io::Error::from)?;
        Ok(Self {
            input,
            resize: signal(SignalKind::window_change())?,
            bytes: VecDeque::new(),
            pending: vec![],
            escape: None,
        })
    }
    pub async fn next(&mut self) -> io::Result<Option<Event>> {
        loop {
            while let Some(b) = self.bytes.pop_front() {
                if self.pending == b"\x1b" && b == 27 {
                    self.pending.clear();
                    self.bytes.push_front(b);
                    return Ok(Some(Event::Key(Key::Esc.into())));
                }
                self.pending.push(b);
                let p = &self.pending;
                if p == b"\x1b" {
                    self.escape = Some(tokio::time::Instant::now() + Duration::from_millis(25));
                    continue;
                }
                self.escape = None;
                if p.starts_with(b"\x1b[200~") {
                    if p.len() > 16_000_000 {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "paste exceeds 16 MB",
                        ));
                    }
                    if !p.ends_with(b"\x1b[201~") {
                        continue;
                    }
                    let value = String::from_utf8_lossy(&p[6..p.len() - 6]).into_owned();
                    self.pending.clear();
                    return Ok(Some(Event::Paste(value)));
                }
                if p.len() > 8192 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "oversized terminal sequence",
                    ));
                }
                // Consume the whole private CSI reply, including secondary device
                // attributes (CSI > ... c), before its digits can become keystrokes.
                if matches!(
                    p.as_slice(),
                    [27, b'[', b'?' | b'>' | b'=', ..] | [27, b']', ..]
                ) {
                    let done = if p[1] == b']' {
                        b == 7 || p.ends_with(b"\x1b\\")
                    } else {
                        (64..=126).contains(&b)
                    };
                    if done {
                        VIEW.with(|v| {
                            let mut v = v.borrow_mut();
                            let ui = v.ui;
                            v.background.report(ui, p)?;
                            v.screen.theme(ui);
                            Ok::<_, io::Error>(())
                        })?;
                        self.pending.clear();
                    }
                    continue;
                }
                // SGR and rxvt mouse coordinates are one-based. Reject malformed
                // zeros before the parser converts to zero-based u16 values.
                if matches!(b, b'M' | b'm')
                    && p.starts_with(b"\x1b[")
                    && p.len() > 3
                    && p[2] != b'M'
                    && p[2..p.len() - 1]
                        .split(|c| *c == b';')
                        .skip(1)
                        .take(2)
                        .any(|s| s.iter().all(|c| matches!(c, b'0' | b'+')))
                {
                    self.pending.clear();
                    continue;
                }
                // xterm modifyOtherKeys, equivalent to CSI 13;modifier u.
                if matches!(
                    p.as_slice(),
                    b"\x1b[27;2;13~" | b"\x1b[27;3;13~" | b"\x1b[27;5;13~"
                ) {
                    self.pending.clear();
                    return Ok(Some(Event::Key(event::KeyEvent::new(
                        Key::Char('j'),
                        Mod::CONTROL,
                    ))));
                }
                let parsed = match terminput::Event::parse_from(p) {
                    Ok(None) => continue,
                    Ok(Some(e)) => terminput_crossterm::to_crossterm(e).ok(),
                    Err(_) => None,
                };
                self.pending.clear();
                if parsed.is_some() {
                    return Ok(parsed);
                }
            }
            let escape = self.escape;
            tokio::select! {
                _=async{if let Some(t)=escape{tokio::time::sleep_until(t).await}else{std::future::pending().await}}=>{
                    self.pending.clear();self.escape=None;
                    return Ok(Some(Event::Key(Key::Esc.into())));
                }
                _=self.resize.recv()=>{let (w,h)=size();return Ok(Some(Event::Resize(w as u16,h as u16)));}
                ready=self.input.readable()=>{
                    let mut guard=ready?;
                    // An external editor can consume the readiness while suspended.
                    // Check queued bytes before reading so stdin's flags stay unchanged.
                    let fd=self.input.get_ref();
                    let mut buf=[0u8;8192];
                    let available=rustix::io::ioctl_fionread(fd)? as usize;
                    if available==0 && guard.ready().is_read_closed(){return Ok(None);}
                    if available<=buf.len(){guard.clear_ready();}
                    if available>0{
                        let n=rustix::io::read(fd,&mut buf[..available.min(8192)])?;
                        if n==0{return Ok(None);}
                        self.bytes.extend(&buf[..n]);
                    }
                }
            }
        }
    }
}
