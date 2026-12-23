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
    let file = File::open(crate::session::home()?)?;
    file.try_lock()
        .context("another sign-in or refresh is in progress")?;
    Ok(file)
}
fn load() -> Result<Option<Account>> {
    #[cfg(target_os = "macos")]
    match super::passwords::get_generic_password(super::SERVICE, "chatgpt") {
        Ok(bytes) => Ok(Some(
            serde_json::from_slice(&bytes).context("invalid sign-in record")?,
        )),
        Err(e) if e.code() == -25300 => Ok(None),
        Err(e) => Err(e.into()),
    }
    #[cfg(not(target_os = "macos"))]
    anyhow::bail!("ChatGPT login requires macOS Keychain")
}
fn save(acct: &Account) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        super::passwords::set_generic_password(
            super::SERVICE,
            "chatgpt",
            &serde_json::to_vec(acct)?,
        )?;
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = acct;
        anyhow::bail!("ChatGPT login requires macOS Keychain")
    }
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
    fn apply(&mut self, grant: Grant) -> Result<()> {
        self.access = grant.access_token;
        self.refresh = grant.refresh_token;
        self.expires = now().saturating_add(grant.expires_in);
        save(self)
    }
}
pub async fn token() -> Result<String> {
    let _guard = lock()?;
    let mut acct = load()?.context("use /login chatgpt")?;
    if acct.expires <= now() + 300 {
        let grant = exchange(&[
            ("grant_type", "refresh_token"),
            ("client_id", &acct.client_id),
            ("refresh_token", &acct.refresh),
        ])
        .await?;
        acct.apply(grant)?;
    }
    Ok(acct.access)
}
// Only called for an ID token received directly from the TLS-authenticated
// token endpoint (OIDC Core 3.1.3.7). Never trust claims from the redirect.
fn subject(jwt: &str, client: &str, nonce: &str) -> Result<String> {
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
    Ok(claims["sub"]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("missing subject")?
        .into())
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
async fn login() -> Result<()> {
    let _guard = lock()?;
    let existing = load()?;
    let host = match &existing {
        Some(a) => a.host.clone(),
        None => host_id()?,
    };
    let client = existing.as_ref().map_or(DYNAMIC, |a| &a.client_id);
    let listener = match TcpListener::bind(("127.0.0.1", 1455)).await {
        Ok(l) => l,
        Err(_) => TcpListener::bind(("127.0.0.1", 0)).await?,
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
    let status = tokio::process::Command::new("/usr/bin/open")
        .arg(url.as_str())
        .env_clear()
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .status()
        .await?;
    ensure!(status.success(), "could not open browser");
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
    let subject = subject(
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
        expires: 0,
        access: String::new(),
        refresh: String::new(),
    }
    .apply(grant)?;
    crate::config::save_preference("chatgpt", true.into())?;
    tui::line!("  ChatGPT connected · direct OpenAI Responses only · use /new to reload");
    Ok(())
}
pub async fn change(sign_in: bool) -> Result<()> {
    if !sign_in {
        ensure!(
            tui::confirm("Delete the local ChatGPT sign-in from macOS Keychain? [y/N]".into())
                .await?,
            "cancelled"
        );
        let _guard = lock()?;
        #[cfg(target_os = "macos")]
        super::passwords::delete_generic_password(super::SERVICE, "chatgpt")?;
        crate::config::save_preference("chatgpt", false.into())?;
        tui::line!("  ChatGPT signed out locally");
        return Ok(());
    }
    ensure!(tui::confirm("Open ChatGPT in your browser and save sign-in tokens in macOS Keychain for direct OpenAI requests? [y/N]".into()).await?,"cancelled");
    tui::work(true, Box::pin(login())).await
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pkce_and_claims() {
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let payload = serde_json::json!({"aud":"local","iss":ISSUER,"exp":now()+60,"nonce":"abc","sub":"fixture"});
        let token = format!("e30.{}.test", URL_SAFE_NO_PAD.encode(payload.to_string()));
        assert_eq!(subject(&token, "local", "abc").unwrap(), "fixture");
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
