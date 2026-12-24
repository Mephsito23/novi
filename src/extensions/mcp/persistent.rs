//! One serialized stdio session per user, project, server specification and
//! resolved environment. Only a failed connect can start a new worker.
use super::*;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, ErrorKind},
    os::{
        fd::{AsFd, OwnedFd},
        unix::{
            fs::{FileTypeExt, MetadataExt, PermissionsExt},
            net::UnixListener as Listener,
        },
    },
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    process::Command,
    time::timeout,
};
const IDLE: Duration = Duration::from_secs(300);
fn path(name: &str, spec: &Server) -> Result<PathBuf> {
    let Server::Stdio {
        env: vars,
        persistent: true,
        ..
    } = spec
    else {
        bail!("expected persistent stdio server")
    };
    let home = crate::session::home()?;
    let mut hash = Sha256::new();
    let mut add = |bytes: &[u8]| {
        hash.update(bytes.len().to_le_bytes());
        hash.update(bytes);
    };
    add(name.as_bytes());
    add(home.as_os_str().as_encoded_bytes());
    add(env::current_dir()?.as_os_str().as_encoded_bytes());
    add(&serde_json::to_vec(spec)?);
    for key in ["PATH", "HOME", "USER", "TMPDIR", "LANG"] {
        add(env::var_os(key).unwrap_or_default().as_encoded_bytes());
    }
    for v in vars.values() {
        add(expand(v, Some(&mut vec![]))?.as_bytes());
    }
    let key = format!("{:x}", hash.finalize());
    let file = format!("{}.sock", &key[..32]);
    let uid = nix::unistd::geteuid().as_raw();
    let mut dir = home.join("mcp");
    if dir.join(&file).as_os_str().len() >= 100 {
        dir = PathBuf::from(format!("/tmp/novi-mcp-{uid}"));
    }
    let dir = crate::session::directory(dir)?;
    let meta = dir.symlink_metadata()?;
    ensure!(
        meta.uid() == uid && meta.mode() & 0o077 == 0,
        "MCP socket directory must be private"
    );
    Ok(dir.join(file))
}
struct SocketFile(PathBuf, u64, u64);
impl Drop for SocketFile {
    fn drop(&mut self) {
        if self
            .0
            .symlink_metadata()
            .is_ok_and(|m| m.dev() == self.1 && m.ino() == self.2)
        {
            let _ = fs::remove_file(&self.0);
        }
    }
}
async fn connect(path: &Path, start: Option<&str>) -> Result<Option<UnixStream>> {
    let lock = crate::platform::private_file()
        .create(true)
        .write(true)
        .open(path.with_file_name("startup.lock"))?;
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(fs::TryLockError::WouldBlock) => {
                tokio::time::sleep(Duration::from_millis(10)).await
            }
            Err(e) => return Err(e.into()),
        }
    }
    match UnixStream::connect(path).await {
        Ok(s) => return Ok(Some(s)),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e)
            if e.kind() == ErrorKind::ConnectionRefused
                && path.symlink_metadata()?.file_type().is_socket() =>
        {
            fs::remove_file(path)?
        }
        Err(e) => return Err(e.into()),
    }
    let Some(name) = start else {
        return Ok(None);
    };
    // Bind before spawning so concurrent clients can immediately queue connections.
    let listener = Listener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    let stdin = OwnedFd::from(listener);
    if let Err(e) = Command::new(env::current_exe()?)
        .args(["mcp", "_serve", name])
        .process_group(0)
        .stdin(Stdio::from(stdin))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        let _ = fs::remove_file(path);
        return Err(e.into());
    }
    Ok(Some(UnixStream::connect(path).await?))
}
pub(super) async fn exchange(mut socket: UnixStream, req: Value) -> Result<Value> {
    let data = serde_json::to_vec(&req)?;
    ensure!(data.len() <= LIMIT, "MCP request too large");
    socket.write_all(&data).await?;
    socket.write_all(b"\n").await?;
    let mut buf = vec![];
    socket
        .take(LIMIT as u64 + 1025)
        .read_to_end(&mut buf)
        .await?;
    ensure!(
        !buf.is_empty() && buf.len() <= LIMIT + 1024,
        "persistent MCP response missing or too large · check effects before retrying"
    );
    let mut reply: Value = serde_json::from_slice(&buf)?;
    if let Some(message) = reply["error"].as_str() {
        bail!("{}", single(message));
    }
    ensure!(
        reply["result"].is_object(),
        "invalid persistent MCP response"
    );
    Ok(reply["result"].take())
}
pub(super) async fn stop(name: &str, server: &Server) -> Result<()> {
    timeout(Duration::from_secs(5), async {
        if let Some(socket) = connect(&path(name, server)?, None).await? {
            exchange(socket, json!({"stop":true})).await?;
        }
        Ok(())
    })
    .await
    .context("MCP stop timeout")?
}
pub(super) async fn request(
    name: &str,
    server: &Server,
    call: Option<(&str, Value)>,
    wait: Duration,
) -> Result<Value> {
    let socket = connect(&path(name, server)?, Some(name))
        .await?
        .context("missing MCP socket")?;
    exchange(socket, json!({"call":call,"timeout":wait.as_secs_f64()})).await
}
pub(super) async fn serve(name: &str) -> Result<()> {
    let listener = Listener::from(io::stdin().as_fd().try_clone_to_owned()?);
    let file = listener
        .local_addr()?
        .as_pathname()
        .context("expected local MCP socket")?
        .to_owned();
    let servers = crate::config::servers()?;
    let spec = servers.get(name).context("unknown MCP server")?;
    ensure!(file == path(name, spec)?, "MCP configuration changed");
    let meta = file.symlink_metadata()?;
    let cleanup = SocketFile(file, meta.dev(), meta.ino());
    listener.set_nonblocking(true)?;
    let listener = UnixListener::from_std(listener)?;
    let mut client: Option<Client> = None;
    loop {
        let incoming = async {
            if let Some(client) = &mut client {
                client.accept(&listener).await
            } else {
                Ok(listener.accept().await?.0)
            }
        };
        let Ok(incoming) = timeout(IDLE, incoming).await else {
            return Ok(());
        };
        let socket = incoming?;
        ensure!(
            socket.peer_cred()?.uid() == nix::unistd::geteuid().as_raw(),
            "MCP peer mismatch"
        );
        let mut input = BufReader::new(socket);
        let mut buf = vec![];
        let n = timeout(
            Duration::from_secs(10),
            (&mut input)
                .take(LIMIT as u64 + 1)
                .read_until(b'\n', &mut buf),
        )
        .await??;
        if n == 0 || n > LIMIT + 1 || !buf.ends_with(b"\n") {
            continue;
        }
        let req: Value = serde_json::from_slice(&buf)?;
        if req["stop"] == true {
            drop(client);
            drop(cleanup);
            input.get_mut().write_all(b"{\"result\":{}}").await?;
            return Ok(());
        }
        let wait = duration(req["timeout"].as_f64().context("missing MCP timeout")?)?;
        let call: Option<(&str, Value)> = serde::Deserialize::deserialize(&req["call"])?;
        let operation = async {
            if client.is_none() {
                client = Some(Client::open(spec).await?);
            }
            client
                .as_mut()
                .context("missing MCP client")?
                .run(call)
                .await
        };
        // A disconnected caller may have timed out while queued. Never replay
        // its request or let its late response become a later caller's result.
        let mut byte = [0];
        let result = tokio::select! {biased;
            _=input.read(&mut byte)=>return Ok(()),
            r=timeout(wait,operation)=>r.context("MCP timeout; check effects before retrying")?,
        };
        let failed = result.is_err();
        let reply = match result {
            Ok(data) => json!({"result":data}),
            Err(e) => json!({"error":single(&format!("{e:#}"))}),
        };
        let data = serde_json::to_vec(&reply)?;
        if failed {
            drop(client);
            drop(cleanup);
            input.get_mut().write_all(&data).await?;
            return Ok(());
        }
        timeout(wait, input.get_mut().write_all(&data)).await??;
    }
}
