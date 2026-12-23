//! Sign in with ChatGPT for local open-source apps. See FreeHand runtime/auth.py
//! and developers.openai.com/siwc/token-sharing-open-source. Only the fixed
//! issuer may receive an authorization code, verifier or refresh token.
use crate::tui;
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fs::File, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    time::timeout,
};

const ISSUER: &str = "https://auth.openai.com";
const RESOURCE: &str = "https://api.openai.com/v1";
const DYNAMIC: &str = "dynamic_agent_client";
const PLAN: &str = "chatgpt.tokens.use.direct";

#[derive(Deserialize, Serialize)]
struct Account {
    client_id: String,
    host: String,
    subject: String,
    #[serde(default)]
    email: Option<String>,
    expires: i64,
    access: String,
    refresh: String,
}
#[derive(Deserialize)]
struct Grant {
    access_token: String,
    refresh_token: String,
    expires_in: i64,
    scope: Option<String>,
    id_token: Option<String>,
}
fn random() -> Result<String> {
    let mut data = [0; 32];
    getrandom::fill(&mut data).map_err(|_| anyhow::anyhow!("secure randomness unavailable"))?;
    Ok(URL_SAFE_NO_PAD.encode(data))
}
fn host_id() -> Result<String> {
    let mut b = [0; 16];
    getrandom::fill(&mut b).map_err(|_| anyhow::anyhow!("secure randomness unavailable"))?;
    b[6] = (b[6] & 15) | 64;
    b[8] = (b[8] & 63) | 128;
    let id = format!("{:032x}", u128::from_be_bytes(b));
    Ok(format!(
        "urn:uuid:{}-{}-{}-{}-{}",
        &id[..8],
        &id[8..12],
        &id[12..16],
        &id[16..20],
        &id[20..]
    ))
}
fn challenge(verifier: &str) -> String {
    use sha2::{Digest, Sha256};
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}
fn lock() -> Result<File> {
    let file = crate::platform::private_file()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(crate::session::home()?.join(".login.lock"))?;
    file.try_lock()
        .context("another sign-in or refresh is in progress")?;
    Ok(file)
}
pub fn key(profile: &str) -> Result<String> {
    ensure!(
        (1..=40).contains(&profile.len())
            && profile
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
        "profile names take 1–40 letters, digits, - or _"
    );
    Ok(if profile == "default" {
        "chatgpt".into()
    } else {
        format!("chatgpt/{profile}")
    })
}
fn load(profile: &str) -> Result<Option<Account>> {
    match super::entry(&key(profile)?)?.get_secret() {
        Ok(bytes) => Ok(Some(
            serde_json::from_slice(&bytes).context("invalid sign-in record")?,
        )),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e.into()),
    }
}
fn activate(connection: &super::services::Connection) -> Result<()> {
    let (_, mut names) = crate::config::profiles()?;
    names.insert(connection.alias.clone());
    crate::config::switch_service(
        Some(connection),
        None,
        &[("chatgpt_profiles", serde_json::to_value(names)?)],
    )
}
pub fn identity(profile: &str) -> Result<String> {
    let acct = load(profile)?.context("missing ChatGPT login")?;
    let name = acct.email.as_deref().unwrap_or(&acct.subject);
    Ok(format!(
        "{} · ChatGPT plan · usage counts toward your plan",
        crate::style::single(name)
    ))
}
async fn exchange(fields: &[(&str, &str)]) -> Result<Grant> {
    let mut form = Url::parse(RESOURCE)?;
    form.query_pairs_mut()
        .extend_pairs(fields.iter().copied())
        .append_pair("resource", RESOURCE);
    let response = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(45))
        .build()?
        .post(format!("{ISSUER}/api/accounts/oauth/token"))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(form.query().unwrap_or_default().to_string())
        .send()
        .await?;
    ensure!(
        response.status().is_success(),
        "ChatGPT token request failed ({}) · use /login chatgpt",
        response.status()
    );
    let grant = response
        .json::<Grant>()
        .await
        .context("invalid token response")?;
    ensure!(
        !grant.access_token.is_empty() && !grant.refresh_token.is_empty() && grant.expires_in > 0,
        "incomplete token response"
    );
    if let Some(scope) = &grant.scope {
        ensure!(
            scope.split_whitespace().any(|s| s == PLAN),
            "ChatGPT plan access was not granted"
        );
    }
    Ok(grant)
}
fn now() -> i64 {
    chrono::Utc::now().timestamp()
}
impl Account {
    fn needs_refresh(&self, rejected: Option<&str>) -> bool {
        // Another process may already have rotated the rejected token.
        self.expires <= now() + 300 || rejected == Some(self.access.as_str())
    }
    fn apply(&mut self, profile: &str, grant: Grant) -> Result<()> {
        self.access = grant.access_token;
        self.refresh = grant.refresh_token;
        self.expires = now().saturating_add(grant.expires_in);
        super::entry(&key(profile)?)?.set_secret(&serde_json::to_vec(self)?)?;
        Ok(())
    }
}
pub async fn token(profile: &str, rejected: Option<&str>) -> Result<String> {
    let _guard = lock()?;
    let mut acct = load(profile)?.context("use /login chatgpt")?;
    if acct.needs_refresh(rejected) {
        let grant = exchange(&[
            ("grant_type", "refresh_token"),
            ("client_id", &acct.client_id),
            ("refresh_token", &acct.refresh),
        ])
        .await?;
        acct.apply(profile, grant)?;
    }
    Ok(acct.access)
}
// Only called for an ID token received directly from the TLS-authenticated
// token endpoint (OIDC Core 3.1.3.7). Never trust claims from the redirect.
fn subject(jwt: &str, client: &str, nonce: &str) -> Result<(String, Option<String>)> {
    let parts: Vec<_> = jwt.split('.').collect();
    ensure!(parts.len() == 3, "invalid ID token");
    let claims: serde_json::Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1])?)?;
    let aud = &claims["aud"];
    ensure!(
        claims["iss"] == ISSUER
            && claims["nonce"] == nonce
            && claims["exp"].as_i64().is_some_and(|t| t > now())
            && (aud == client
                || aud
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v == client)))
            && claims.get("azp").is_none_or(|a| a == client),
        "invalid ChatGPT identity claims"
    );
    let email = claims["email"]
        .as_str()
        .filter(|s| s.len() <= 254 && s.contains('@') && !s.chars().any(char::is_control))
        .map(str::to_owned);
    Ok((
        claims["sub"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("missing subject")?
            .into(),
        email,
    ))
}
async fn callback(listener: TcpListener, state: &str) -> Result<HashMap<String, String>> {
    loop {
        let (mut socket, _) = listener.accept().await?;
        let mut line = String::new();
        if !matches!(
            timeout(
                Duration::from_secs(3),
                BufReader::new((&mut socket).take(16384)).read_line(&mut line)
            )
            .await,
            Ok(Ok(_))
        ) {
            continue;
        }
        let mut params = HashMap::new();
        let valid = line
            .strip_prefix("GET /auth/callback?")
            .and_then(|s| s.split_once(' '))
            .and_then(|(q, _)| Url::parse(&format!("http://127.0.0.1/?{q}")).ok())
            .is_some_and(|u| {
                u.query_pairs()
                    .all(|(k, v)| params.insert(k.into_owned(), v.into_owned()).is_none())
            })
            && params.get("state").is_some_and(|s| s == state);
        let result = if valid { "200 OK" } else { "400 Bad Request" };
        let page = format!(
            "HTTP/1.1 {result}\r\nConnection: close\r\nCache-Control: no-store\r\nContent-Type: text/plain\r\n\r\nReturn to novi to check sign-in."
        );
        let _ = socket.write_all(page.as_bytes()).await;
        if valid {
            return Ok(params);
        }
    }
}
fn instructions(port: u16, ssh: bool) -> String {
    if ssh {
        format!(
            "SSH · forward on the local machine: ssh -N -L {port}:127.0.0.1:{port} user@host · then open the link locally"
        )
    } else {
        "Open this link if your browser did not open".into()
    }
}
async fn login(connection: &super::services::Connection, options: &super::Login) -> Result<()> {
    let profile = &connection.alias;
    let _guard = lock()?;
    let existing = load(profile)?;
    ensure!(
        !options.new_account || existing.is_none(),
        "profile already exists · choose another name"
    );
    let host = match &existing {
        Some(a) => a.host.clone(),
        None => host_id()?,
    };
    let client = existing.as_ref().map_or(DYNAMIC, |a| &a.client_id);
    let listener = match TcpListener::bind(("127.0.0.1", options.port.unwrap_or(1455))).await {
        Ok(l) => l,
        Err(_) if options.port.is_none() => TcpListener::bind(("127.0.0.1", 0)).await?,
        Err(e) => return Err(e).context("cannot bind requested ChatGPT callback port"),
    };
    let redirect = format!("http://{}/auth/callback", listener.local_addr()?);
    let (verifier, state, nonce) = (random()?, random()?, random()?);
    let mut url = Url::parse(&format!("{ISSUER}/api/accounts/authorize"))?;
    url.query_pairs_mut().extend_pairs([
        ("client_id", client),
        ("response_type", "code"),
        ("redirect_uri", &redirect),
        (
            "scope",
            &format!("openid profile email offline_access resource.invoke {PLAN}"),
        ),
        ("resource", RESOURCE),
        ("state", &state),
        ("nonce", &nonce),
        ("code_challenge", &challenge(&verifier)),
        ("code_challenge_method", "S256"),
        ("ext_agent_host_id", &host),
    ]);
    if existing.is_none() {
        url.query_pairs_mut().append_pair("agent_name_hint", "novi");
    }
    tui::phase("Continue with ChatGPT in your browser");
    let ssh = std::env::var_os("SSH_CONNECTION").is_some() || std::env::var_os("SSH_TTY").is_some();
    tui::login_url(
        url.to_string(),
        &instructions(listener.local_addr()?.port(), ssh),
    );
    if options.copy_link && tui::copy(url.to_string()).is_err() {
        tui::line!("  Clipboard unavailable · copy the displayed link manually");
    }
    if !ssh && !options.no_browser {
        #[cfg(target_os = "macos")]
        let mut open = tokio::process::Command::new("/usr/bin/open");
        #[cfg(all(unix, not(target_os = "macos")))]
        let mut open = tokio::process::Command::new("/usr/bin/xdg-open");
        #[cfg(windows)]
        let mut open = {
            let mut cmd = tokio::process::Command::new(
                std::path::PathBuf::from(
                    std::env::var_os("SystemRoot").context("missing SystemRoot")?,
                )
                .join("System32/rundll32.exe"),
            );
            cmd.arg("url.dll,FileProtocolHandler");
            cmd
        };
        let _ = timeout(
            Duration::from_secs(5),
            open.arg(url.as_str())
                .current_dir(crate::session::home()?)
                .env_clear()
                .envs(std::env::vars_os().filter(|(k, _)| {
                    matches!(
                        k.to_str(),
                        Some(
                            "HOME"
                                | "DISPLAY"
                                | "WAYLAND_DISPLAY"
                                | "XDG_RUNTIME_DIR"
                                | "DBUS_SESSION_BUS_ADDRESS"
                                | "SystemRoot"
                        )
                    )
                }))
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true)
                .status(),
        )
        .await;
    }
    let params = timeout(Duration::from_secs(600), callback(listener, &state))
        .await
        .context("sign-in timed out")??;
    ensure!(!params.contains_key("error"), "ChatGPT sign-in cancelled");
    let code = params
        .get("code")
        .filter(|s| !s.is_empty())
        .context("missing authorization code")?;
    let issued = params.get("client_id").map_or(client, String::as_str);
    ensure!(
        !issued.is_empty() && issued != DYNAMIC && (client == DYNAMIC || issued == client),
        "invalid client registration"
    );
    let grant = exchange(&[
        ("grant_type", "authorization_code"),
        ("code", code),
        ("code_verifier", &verifier),
        ("client_id", issued),
        ("redirect_uri", &redirect),
    ])
    .await?;
    ensure!(grant.scope.is_some(), "missing ChatGPT scopes");
    let (subject, email) = subject(
        grant.id_token.as_deref().context("missing ID token")?,
        issued,
        &nonce,
    )?;
    ensure!(
        existing.as_ref().is_none_or(|a| a.subject == subject),
        "account changed · sign out first"
    );
    Account {
        client_id: issued.into(),
        host,
        subject,
        email,
        expires: 0,
        access: String::new(),
        refresh: String::new(),
    }
    .apply(profile, grant)?;
    activate(connection)?;
    tui::line!(
        "  ChatGPT connected · {} · /usage for plan usage",
        identity(profile)?
    );
    Ok(())
}
fn revocation_endpoint(issuer: &str, endpoint: &str) -> Result<Url> {
    let url = Url::parse(endpoint)?;
    ensure!(
        url.origin() == Url::parse(issuer)?.origin()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
            && url.query().is_none(),
        "unexpected revocation endpoint"
    );
    Ok(url)
}
async fn revoke(issuer: &str, account: &Account) -> Result<()> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(8))
        .build()?;
    let discovery = client
        .get(format!("{issuer}/.well-known/openid-configuration"))
        .send()
        .await?;
    ensure!(discovery.status().is_success(), "discovery failed");
    let data = discovery.json::<serde_json::Value>().await?;
    let endpoint = revocation_endpoint(
        issuer,
        data["revocation_endpoint"]
            .as_str()
            .context("missing revocation endpoint")?,
    )?;
    let mut form = Url::parse(issuer)?;
    form.query_pairs_mut()
        .append_pair("token", &account.refresh)
        .append_pair("token_type_hint", "refresh_token")
        .append_pair("client_id", &account.client_id);
    let response = client
        .post(endpoint)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(form.query().unwrap_or_default().to_owned())
        .send()
        .await?;
    ensure!(response.status().is_success(), "revocation unconfirmed");
    Ok(())
}

pub async fn change(sign_in: bool, requested: Option<&str>, options: &super::Login) -> Result<()> {
    let (current, mut profiles) = crate::config::profiles()?;
    let fresh;
    let profile = if options.new_account && requested.is_none() {
        fresh = tui::ask("ChatGPT profile", "A new local name for this account", "")
            .await?
            .context("cancelled")?;
        fresh.as_str()
    } else {
        requested.or(current.as_deref()).unwrap_or("default")
    };
    ensure!(
        !options.new_account || !profiles.contains(profile),
        "profile already exists · choose another name"
    );
    let account = key(profile)?;
    if !sign_in {
        ensure!(profiles.contains(profile), "unknown ChatGPT profile");
        ensure!(
            tui::confirm(format!(
                "Revoke the refresh token for ChatGPT profile {profile} at auth.openai.com and remove the local login even if revocation fails? [y/N]"
            ))
            .await?,
            "cancelled"
        );
        let _guard = lock()?;
        let revoked = match load(profile)? {
            Some(acct) if !acct.refresh.is_empty() => revoke(ISSUER, &acct).await.is_ok(),
            _ => false,
        };
        tui::line!(
            "  ChatGPT · {}",
            if revoked {
                "revocation confirmed"
            } else {
                "revocation not confirmed · disconnect the app in ChatGPT settings"
            }
        );
        match super::entry(&account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => {}
            Err(e) => return Err(e).context("local credential removal failed"),
        }
        profiles.remove(profile);
        let changes = [("chatgpt_profiles", serde_json::to_value(profiles)?)];
        crate::config::switch_service(None, Some(&format!("profile/chatgpt/{profile}")), &changes)?;
        tui::line!("  ChatGPT profile {profile} signed out locally");
        return Ok(());
    }
    ensure!(
        std::env::var_os("OPENAI_API_KEY").is_none(),
        "unset OPENAI_API_KEY to use a ChatGPT plan"
    );
    let connection = super::services::Connection::chatgpt(profile)?;
    if requested.is_some() && profiles.contains(profile) {
        ensure!(
            tui::confirm(format!(
                "Use ChatGPT profile {profile} for new direct OpenAI sessions? [y/N]"
            ))
            .await?,
            "cancelled"
        );
        let _guard = lock()?;
        let who = identity(profile)?;
        activate(&connection)?;
        tui::line!("  ChatGPT profile {profile} selected · {who}");
        return Ok(());
    }
    let copy = if options.copy_link {
        " and copy the sign-in URL to the clipboard"
    } else {
        ""
    };
    ensure!(tui::confirm(format!("Start ChatGPT login for {profile}{copy}, store tokens in the system credential store and use the plan for new sessions? [y/N]")).await?,"cancelled");
    tui::work(true, Box::pin(login(&connection, options))).await
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn revocation_requires_same_issuer_and_does_not_follow_redirects() {
        use tokio::io::AsyncReadExt;
        for url in [
            "https://auth.openai.com.attacker.invalid/revoke",
            "http://auth.openai.com/revoke",
            "https://user@auth.openai.com/revoke",
            "https://auth.openai.com:8080/revoke",
        ] {
            assert!(revocation_endpoint(ISSUER, url).is_err());
        }
        let account = Account {
            client_id: "test-client".into(),
            host: String::new(),
            subject: "demo".into(),
            email: None,
            expires: 0,
            access: "never-send-access".into(),
            refresh: "refresh&test".into(),
        };
        assert!(account.needs_refresh(None));
        let account = Account {
            expires: now() + 3600,
            ..account
        };
        assert!(!account.needs_refresh(None));
        assert!(account.needs_refresh(Some("never-send-access")));
        assert!(!account.needs_refresh(Some("previous-token")));
        for status in [200, 307] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let issuer = format!("http://{}", listener.local_addr().unwrap());
            let server = async {
                for i in 0..2 {
                    let mut sock = BufReader::new(listener.accept().await.unwrap().0);
                    let mut headers = String::new();
                    while !headers.ends_with("\r\n\r\n") {
                        assert_ne!(sock.read_line(&mut headers).await.unwrap(), 0);
                    }
                    assert!(
                        !headers.contains("refresh&test") && !headers.contains("never-send-access")
                    );
                    let (code, body) = if i == 0 {
                        assert!(headers.starts_with("GET /.well-known/openid-configuration "));
                        (
                            200,
                            serde_json::json!({"revocation_endpoint":format!("{issuer}/revoke")})
                                .to_string(),
                        )
                    } else {
                        assert!(headers.starts_with("POST /revoke "));
                        let len = headers
                            .lines()
                            .find_map(|s| s.strip_prefix("content-length: "))
                            .unwrap()
                            .parse()
                            .unwrap();
                        let mut data = vec![0; len];
                        sock.read_exact(&mut data).await.unwrap();
                        assert_eq!(
                            String::from_utf8(data).unwrap(),
                            "token=refresh%26test&token_type_hint=refresh_token&client_id=test-client"
                        );
                        (status, String::new())
                    };
                    sock.get_mut().write_all(format!("HTTP/1.1 {code} test\r\nLocation: {issuer}/unexpected\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
                }
            };
            let (result, ()) = timeout(Duration::from_secs(4), async {
                tokio::join!(revoke(&issuer, &account), server)
            })
            .await
            .unwrap();
            assert_eq!(result.is_ok(), status == 200);
        }
    }
    #[test]
    fn legacy_key_and_remote_callback_are_scoped() {
        assert_eq!(key("default").unwrap(), "chatgpt");
        assert_eq!(key("work").unwrap(), "chatgpt/work");
        assert!(key("../other").is_err());
        assert!(instructions(1745, true).contains("1745:127.0.0.1:1745"));
        assert!(!instructions(1745, false).contains("ssh"));
    }
    #[test]
    fn pkce_and_claims() {
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let payload = serde_json::json!({"aud":"local","iss":ISSUER,"exp":now()+60,"nonce":"abc","sub":"fixture","email":"fixture@example.org"});
        let token = format!("e30.{}.test", URL_SAFE_NO_PAD.encode(payload.to_string()));
        assert_eq!(
            subject(&token, "local", "abc").unwrap(),
            ("fixture".into(), Some("fixture@example.org".into()))
        );
        assert!(subject(&token, "other", "abc").is_err());
        assert!(subject(&token, "local", "other").is_err());
    }
    #[tokio::test]
    async fn callback_ignores_wrong_state_and_duplicated_codes() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let send = async {
            for q in [
                "state=x&code=wrong",
                "state=y&code=a&code=b",
                "state=y&code=right",
            ] {
                let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
                socket
                    .write_all(format!("GET /auth/callback?{q} HTTP/1.1\r\n\r\n").as_bytes())
                    .await
                    .unwrap();
            }
        };
        let (_, params) = timeout(Duration::from_secs(5), async {
            tokio::join!(send, callback(listener, "y"))
        })
        .await
        .unwrap();
        assert_eq!(params.unwrap()["code"], "right");
    }
}
