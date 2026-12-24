//! The parent resolves configured environment references and holds ACP client settings.
//! Approved Bash receives only a private, per-turn socket and names.
use super::*;
use futures_util::{StreamExt, stream::FuturesUnordered};
use std::path::{Path, PathBuf};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::Mutex,
    time::timeout,
};

const ENV: &str = "NOVI_ACP_MCP";
tokio::task_local! {static BINDING:String;}
pub fn mcp_env() -> Option<(&'static str, String)> {
    BINDING.try_with(|s| (ENV, s.clone())).ok()
}

pub(super) fn visible_servers() -> Result<Servers> {
    let mut servers = crate::config::servers()?;
    let Some(dir) = env::var_os("NOVI_SESSION") else {
        return Ok(servers);
    };
    let metadata = PathBuf::from(dir).join("session.json");
    let Some(bytes) = crate::session::read(&metadata)? else {
        ensure!(env::var_os(ENV).is_none(), "missing session MCP binding");
        return Ok(servers);
    };
    let info: crate::session::Info = serde_json::from_slice(&bytes)?;
    for name in &info.acp_mcp_names {
        servers.remove(name);
    }
    if let Some(binding) = env::var_os(ENV) {
        let (path, names): (PathBuf, Vec<String>) =
            serde_json::from_slice(binding.as_encoded_bytes())?;
        for name in names {
            ensure!(
                info.acp_mcp_names.contains(&name) || servers.contains_key(&name),
                "invalid session MCP binding"
            );
            servers.insert(name, Server::Session(path.clone()));
        }
    }
    Ok(servers)
}
pub(super) async fn request(
    path: &Path,
    name: &str,
    call: Option<(&str, Value)>,
    wait: Duration,
) -> Result<Value> {
    let socket = UnixStream::connect(path)
        .await
        .context("Reconnect the ACP client")?;
    persistent::exchange(
        socket,
        json!({"server":name,"call":call,"timeout":wait.as_secs_f64()}),
    )
    .await
}

#[derive(Deserialize)]
struct Pair {
    name: String,
    value: String,
}
fn settings(raw: &Value, http: bool) -> Result<Pairs> {
    let mut values = Pairs::new();
    for pair in Vec::<Pair>::deserialize(raw)? {
        let key = if http {
            pair.name.to_ascii_lowercase()
        } else {
            pair.name
        };
        ensure!(
            values.insert(key, pair.value).is_none(),
            "duplicate setting"
        );
    }
    Ok(values)
}

struct Slot {
    spec: Server,
    client: Mutex<Option<Client>>,
}
#[derive(Default)]
pub struct Broker {
    slots: BTreeMap<String, Slot>,
    global: Servers,
}
impl Broker {
    pub fn new(raw: &[Value], global: &[String]) -> Result<Self> {
        ensure!(raw.len() <= 64, "too many servers");
        let mut broker = Self::default();
        for item in raw {
            let name = item["name"].as_str().context("missing name")?;
            ensure!(
                name.len() <= 128
                    && valid_name(name)
                    && !broker.slots.contains_key(name)
                    && !global.iter().any(|n| n == name),
                "invalid or duplicate server"
            );
            let kind = match item.get("type") {
                Some(t) => t.as_str().context("invalid transport")?,
                None => "stdio",
            };
            let spec = match kind {
                "stdio" => Server::Stdio {
                    command: item["command"]
                        .as_str()
                        .context("missing command")?
                        .to_owned(),
                    args: Vec::<String>::deserialize(&item["args"])?,
                    env: settings(&item["env"], false)?,
                    cwd: None,
                    persistent: false,
                },
                "http" => {
                    let url = item["url"].as_str().context("missing URL")?;
                    ensure!(address(url)?.port() != Some(0), "invalid port");
                    Server::Http {
                        url: url.to_owned(),
                        headers: settings(&item["headers"], true)?,
                    }
                }
                _ => bail!("unsupported MCP transport"),
            };
            spec.validate(true)?;
            broker.slots.insert(
                name.to_owned(),
                Slot {
                    spec,
                    client: Mutex::new(None),
                },
            );
        }
        Ok(broker)
    }
    // Snapshot at session open. Commands executed later cannot add new
    // environment references for this broker to resolve in the parent.
    pub fn with_globals(mut self, info: &crate::session::Info) -> Result<Self> {
        self.global = crate::config::servers()?;
        self.global.retain(|name, spec| {
            if info.acp_mcp_names.contains(name) {
                return false;
            }
            let values = match spec {
                Server::Stdio { env, .. } => env,
                Server::Http { headers, .. } => headers,
                Server::Session(_) => return false,
            };
            values.values().any(|v| v.contains("${"))
        });
        Ok(self)
    }
    pub fn names(&self) -> impl Iterator<Item = &String> {
        self.slots.keys()
    }
    pub async fn during(&self, task: impl Future<Output = Result<()>>) -> Result<()> {
        if self.slots.is_empty() && self.global.is_empty() {
            return task.await;
        }
        let temp = tempfile::Builder::new()
            .prefix("novi-acp-")
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .tempdir_in("/tmp")?;
        let path = temp.path().join("mcp.sock");
        let listener = UnixListener::bind(&path)?;
        let binding = serde_json::to_string(&(
            path,
            self.names().chain(self.global.keys()).collect::<Vec<_>>(),
        ))?;
        tokio::select! {
            result = BINDING.scope(binding, task) => result,
            error = Box::pin(self.serve(listener)) => error,
        }
    }
    async fn serve(&self, listener: UnixListener) -> Result<()> {
        let mut pending = FuturesUnordered::new();
        loop {
            tokio::select! {
                socket = listener.accept(), if pending.len() < 32 => {
                    let (socket, _) = socket?;
                    if socket.peer_cred()?.uid() == nix::unistd::geteuid().as_raw() {
                        pending.push(self.handle(socket));
                    }
                }
                Some(_) = pending.next(), if !pending.is_empty() => {}
            }
        }
    }
    async fn handle(&self, socket: UnixStream) -> Result<()> {
        let mut input = BufReader::new(socket);
        let mut line = Vec::new();
        timeout(
            Duration::from_secs(5),
            (&mut input)
                .take(LIMIT as u64 + 1)
                .read_until(b'\n', &mut line),
        )
        .await??;
        ensure!(line.ends_with(b"\n"), "invalid request");
        let msg: Value = serde_json::from_slice(&line)?;
        let wait = duration(msg["timeout"].as_f64().context("missing timeout")?)?
            .min(Duration::from_secs(120));
        let mut byte = [0];
        let reply = tokio::select! {
            biased;
            _ = input.read(&mut byte) => return Ok(()),
            result = timeout(wait, self.invoke(&msg, wait)) => match result {
                Ok(Ok(data)) => json!({"result":data}),
                _ => json!({"error":"Session MCP request failed. Check effects before retrying."}),
            }
        };
        timeout(
            Duration::from_secs(5),
            input.get_mut().write_all(&serde_json::to_vec(&reply)?),
        )
        .await??;
        Ok(())
    }
    async fn invoke(&self, msg: &Value, wait: Duration) -> Result<Value> {
        let name = msg["server"].as_str().context("missing server")?;
        let call: Option<(&str, Value)> = Deserialize::deserialize(&msg["call"])?;
        if let Some(server) = self.global.get(name) {
            return run_server(name, server, call, wait).await;
        }
        let slot = self.slots.get(name).context("unknown server")?;
        let mut guard = slot.client.try_lock()?;
        // Dropping an in-flight request on cancel or disconnect drops its entire process group.
        let mut client = match guard.take() {
            Some(client) => client,
            None => Client::connect(&slot.spec, true).await?,
        };
        let data = client.run(call).await?;
        *guard = Some(client);
        Ok(data)
    }
}
