//! Read-only Xbox client. Xbox sessions are held in memory.
use crate::data::{enrich, Facts, Game, R};
use crate::{
    remember::{self, Method, Saved},
    wam,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine as _};
use rand::{rngs::OsRng, RngCore};
use reqwest::{
    blocking::{Client, RequestBuilder},
    header::{HeaderValue, AUTHORIZATION},
};
use serde_json::{json, Value as V};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    io::{Read, Write},
    net::TcpListener,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};
use zeroize::{Zeroize, Zeroizing as Secret};
pub type Stop = Arc<AtomicBool>;
mod readers;
pub(crate) use readers::{read_achievements, Reader};

/// An Xbox Live token (XSTS) credential: user hash plus token, with expiry.
///
/// The token and user hash are zeroized on drop and redacted in `Debug` output
/// so raw secrets never reach logs.
pub struct Xbl3Credential {
    pub uhs: String,
    pub not_after: SystemTime,
    pub token: String,
}

impl std::fmt::Debug for Xbl3Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Xbl3Credential")
            .field("uhs", &self.uhs)
            .field("token", &"<redacted>")
            .field("not_after", &self.not_after)
            .finish()
    }
}

impl Drop for Xbl3Credential {
    fn drop(&mut self) {
        self.token.zeroize();
        self.uhs.zeroize();
    }
}

impl Xbl3Credential {
    /// The `XBL3.0 x=<uhs>;<token>` value for the `Authorization` header.
    pub fn header_value(&self) -> String {
        format!("XBL3.0 x={};{}", self.uhs, self.token)
    }

    /// The `x:XBL3.0 x=<uhs>;<token>` value used for Xbox event tickets.
    pub fn event_header_value(&self) -> String {
        format!("x:XBL3.0 x={};{}", self.uhs, self.token)
    }

    /// The `tickets` header value `"1"="x:XBL3.0 x=<uhs>;<token>"`.
    pub fn tickets_header_value(&self) -> String {
        format!("\"1\"=\"{}\"", self.event_header_value())
    }

    /// Uppercase SHA-256 fingerprint of the event token value (matches C# EventTokenIssuerExpiry).
    pub fn fingerprint(&self) -> String {
        event_token_fingerprint(&self.event_header_value())
    }

    /// True when the credential is still valid, allowing for clock skew.
    pub fn is_usable(&self, skew: Duration) -> bool {
        SystemTime::now()
            .checked_add(skew)
            .is_some_and(|deadline| deadline < self.not_after)
    }
}

pub fn event_token_fingerprint(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02X}");
    }
    out
}

/// Extract the user hash (`uhs`) from an `XBL3.0 x=<hash>;...` or `x:XBL3.0 x=<hash>;...` token.
pub fn event_token_user_hash(value: &str) -> Option<String> {
    let trimmed = value.trim().trim_matches('"');
    let rest = if trimmed.len() >= 2 && trimmed[..2].eq_ignore_ascii_case("x:") {
        &trimmed[2..]
    } else {
        trimmed
    };
    if rest.len() < 7 || !rest[..6].eq_ignore_ascii_case("XBL3.0") {
        return None;
    }
    let after_ver = &rest[6..];
    if !after_ver.starts_with(|c: char| c.is_ascii_whitespace()) {
        return None;
    }
    let after_ws = after_ver.trim_start_matches(|c: char| c.is_ascii_whitespace());
    if after_ws.len() < 3 || !after_ws[..2].eq_ignore_ascii_case("x=") {
        return None;
    }
    let hash_and_rest = &after_ws[2..];
    let semi = hash_and_rest.find(';')?;
    let hash = &hash_and_rest[..semi];
    if hash.is_empty() || hash == "-" || hash.chars().any(char::is_whitespace) {
        return None;
    }
    Some(hash.to_owned())
}

/// Only a definite mismatch counts: an unreadable or redacted hash on either side
/// is not proof of a different account, and Xbox rejects a wrong token anyway.
pub fn event_token_is_different_user(token: &str, authorization: &str) -> bool {
    match (
        event_token_user_hash(token),
        event_token_user_hash(authorization),
    ) {
        (Some(token_hash), Some(session_hash)) => token_hash != session_hash,
        _ => false,
    }
}

/// Normalize a raw event token or `tickets` header snippet into `x:XBL3.0 x=<uhs>;<token>`.
pub fn normalize_event_token(token: &str) -> Option<String> {
    let mut value = token.trim().to_owned();
    if value.is_empty() {
        return None;
    }
    // Accept the value copied directly from the `tickets` request header:
    // optional `tickets:` followed by `"1"="<token>"`.
    let lower = value.to_ascii_lowercase();
    if let Some(pos) = lower.find("\"1\"") {
        let after = value[pos + 3..].trim_start();
        if let Some(after_eq) = after.strip_prefix('=') {
            let after_eq = after_eq.trim_start();
            if let Some(inner) = after_eq.strip_prefix('"') {
                if let Some(end_quote) = inner.find('"') {
                    value = inner[..end_quote].to_owned();
                }
            }
        }
    }
    value = value.trim().trim_matches('"').to_owned();
    let lower = value.to_ascii_lowercase();
    let start = lower
        .find("x:xbl3.0 x=")
        .or_else(|| lower.find("xbl3.0 x="));
    if let Some(idx) = start {
        if idx > 0 {
            value = value[idx..].to_owned();
        }
    }
    if value.len() >= 9 && value[..9].eq_ignore_ascii_case("XBL3.0 x=") {
        value = format!("x:{value}");
    }
    let sep = value.find(';')?;
    if value.len() < 11
        || !value[..11].eq_ignore_ascii_case("x:XBL3.0 x=")
        || sep < 14
        || sep == value.len() - 1
    {
        return None;
    }
    Some(value)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventTokenValidation {
    pub valid: bool,
    pub expires_at: Option<SystemTime>,
    pub message: String,
}

/// Validate an event token string, checking format and JWT `exp` claim when present.
pub fn validate_event_token(token: &str) -> EventTokenValidation {
    if token.trim().is_empty() {
        return EventTokenValidation {
            valid: false,
            expires_at: None,
            message: "No event token is saved.".into(),
        };
    }
    let Some(value) = normalize_event_token(token) else {
        return EventTokenValidation {
            valid: false,
            expires_at: None,
            message:
                "The event token format could not be recognized. Copy the complete x:XBL3.0 value."
                    .into(),
        };
    };
    let jwt = match value.rfind(';') {
        Some(i) => &value[i + 1..],
        None => "",
    };
    let parts: Vec<&str> = jwt.split('.').collect();
    if parts.len() != 3 {
        return EventTokenValidation {
            valid: true,
            expires_at: None,
            message:
                "Event token ready · expiration will be verified by Xbox when it is used.".into(),
        };
    }
    let payload_b64 = parts[1].trim_end_matches('=');
    let decoded = B64.decode(payload_b64).ok();
    let exp_secs = decoded
        .as_deref()
        .and_then(|b| serde_json::from_slice::<V>(b).ok())
        .and_then(|doc| doc.get("exp").and_then(V::as_i64));
    let Some(seconds) = exp_secs else {
        return EventTokenValidation {
            valid: true,
            expires_at: None,
            message:
                "Event token ready · expiration will be verified by Xbox when it is used.".into(),
        };
    };
    if seconds < 0 {
        return EventTokenValidation {
            valid: false,
            expires_at: Some(SystemTime::UNIX_EPOCH),
            message: "The saved event token is expired.".into(),
        };
    }
    let expires_at = SystemTime::UNIX_EPOCH + Duration::from_secs(seconds as u64);
    let min_valid = SystemTime::now() + Duration::from_secs(60);
    if expires_at <= min_valid {
        return EventTokenValidation {
            valid: false,
            expires_at: Some(expires_at),
            message: "The saved event token is expired.".into(),
        };
    }
    let remaining_mins = expires_at
        .duration_since(SystemTime::now())
        .map(|d| d.as_secs() / 60)
        .unwrap_or(0);
    EventTokenValidation {
        valid: true,
        expires_at: Some(expires_at),
        message: format!("Event token ready · expires in ~{remaining_mins} min"),
    }
}

/// Parse a validated raw event token into an `Xbl3Credential` using JWT `exp` or issuer expiry.
pub fn parse_event_token_credential(
    raw: &str,
    issuer_expiry: Option<SystemTime>,
) -> R<Xbl3Credential> {
    let check = validate_event_token(raw);
    if !check.valid {
        return Err(check.message);
    }
    let normalized = normalize_event_token(raw).ok_or("Invalid event token format.")?;
    let uhs = event_token_user_hash(&normalized).ok_or("Missing user hash in event token.")?;
    let semi = normalized.find(';').ok_or("Invalid event token format.")?;
    let token = normalized[semi + 1..].to_owned();
    if token.is_empty() || token.len() > 131_072 || token.chars().any(char::is_whitespace) {
        return Err("Invalid event token value.".into());
    }
    let not_after = check
        .expires_at
        .or(issuer_expiry)
        .unwrap_or_else(|| SystemTime::now() + Duration::from_secs(3600));
    if not_after <= SystemTime::now() + Duration::from_secs(60) {
        return Err("The saved event token is expired.".into());
    }
    Ok(Xbl3Credential {
        uhs,
        not_after,
        token,
    })
}

/// Issuer expiry metadata keyed by SHA-256 token fingerprint (never stores raw secrets).
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct EventTokenExpiryMeta {
    pub fingerprint: String,
    pub expires_at_unix: u64,
}

impl EventTokenExpiryMeta {
    pub fn from_credential(cred: &Xbl3Credential) -> Option<Self> {
        let secs = cred
            .not_after
            .duration_since(SystemTime::UNIX_EPOCH)
            .ok()?
            .as_secs();
        Some(Self {
            fingerprint: cred.fingerprint(),
            expires_at_unix: secs,
        })
    }

    pub fn expiry_for_token(&self, token: &str) -> Option<SystemTime> {
        if self.fingerprint == event_token_fingerprint(token) {
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(self.expires_at_unix))
        } else {
            None
        }
    }
}

/// Guarded diagnostic log (enabled only when `LABS_DEBUG_XBOX` is set).
/// Never pass tokens, cookies, auth headers, or raw query strings.
pub(crate) fn debug_log(line: &str) {
    if std::env::var_os("LABS_DEBUG_XBOX").is_some() {
        eprintln!("[xbox] {line}");
        let dir = crate::data::local().join("Achievement Labs Native");
        if std::fs::create_dir_all(&dir).is_ok() {
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join("xbox-debug.log"))
            {
                let _ = writeln!(f, "{line}");
            }
        }
    }
}

pub(crate) const XBOX_APP_CLIENT_ID: &str = "000000004424da1f";
const LOGIN: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0/authorize";
const TOKEN: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0/token";
const XDEVICE: &str = "https://device.auth.xboxlive.com/device/authenticate";
const XTITLE: &str = "https://title.auth.xboxlive.com/title/authenticate";
const XSISU: &str = "https://sisu.xboxlive.com/authorize";
const XUSER: &str = "https://user.auth.xboxlive.com/user/authenticate";
const XSTS: &str = "https://xsts.auth.xboxlive.com/xsts/authorize";
const XSTS_LIVE_RP: &str = "http://xboxlive.com";
const XSTS_EVENTS_RP: &str = "http://events.xboxlive.com";
const PROFILE: &str =
    "https://profile.xboxlive.com/users/me/profile/settings?settings=Gamertag,GameDisplayPicRaw,Gamerscore";
const PROFILE_TAG: &str =
    "https://profile.xboxlive.com/users/me/profile/settings?settings=Gamertag";
const ONE_COLLECTOR: &str = "https://v20.events.data.microsoft.com/OneCollector/1.0/";
const CALLBACK: &str = "http://127.0.0.1:53697/callback";
pub(crate) const SCOPE: &str = "XboxLive.signin";
const KEEP_SCOPE: &str = "XboxLive.signin XboxLive.offline_access";
const BAD: &str = "Xbox returned an unexpected response. No local data changed.";
static USE_ENGLISH: std::sync::atomic::AtomicBool=std::sync::atomic::AtomicBool::new(true);
pub fn language(enabled:bool){USE_ENGLISH.store(enabled,std::sync::atomic::Ordering::Relaxed)}
fn locale()->String{
    if !USE_ENGLISH.load(std::sync::atomic::Ordering::Relaxed){
        let mut buf=[0u16;85];
        let n=unsafe{windows_sys::Win32::Globalization::GetUserDefaultLocaleName(buf.as_mut_ptr(),buf.len() as i32)};
        if n>1 {return String::from_utf16_lossy(&buf[..n as usize-1]);}
    }
    "en-US".into()
}
pub(crate) const NETWORK: &str = "Connection failed. Check your network and try again.";
const CANCEL: &str = "Operation cancelled.";
pub(crate) const EXPIRED: &str = "Your Xbox session expired. Sign in again.";
const LIMIT: usize = 8 * 1024 * 1024;
const TITLEHUB_LIMIT: usize = 128 * 1024 * 1024;
const TITLEHUB_DECORATION: &str =
    "Achievement";
pub fn guid(s: &str) -> bool {
    s.len() == 36
        && s != "00000000-0000-0000-0000-000000000000"
        && s.bytes().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}
pub(crate) fn is_xbox_app_client(s: &str) -> bool {
    s.trim().eq_ignore_ascii_case(XBOX_APP_CLIENT_ID)
}
pub fn client_id(s: &str) -> bool {
    let t = s.trim();
    guid(t) || (t.len() == 16 && t.bytes().all(|b| b.is_ascii_hexdigit()))
}
fn running(stop: &Stop) -> R<()> {
    if stop.load(Ordering::Acquire) {
        Err(CANCEL.into())
    } else {
        Ok(())
    }
}
fn random() -> String {
    let mut b = [0u8; 32];
    OsRng.fill_bytes(&mut b);
    B64.encode(b)
}
fn challenge(v: &str) -> String {
    B64.encode(Sha256::digest(v.as_bytes()))
}
fn login_url(id: &str, state: &str, verifier: &str, redirect: &str, remember: bool) -> R<url::Url> {
    if !guid(id) {
        return Err("Use the public client ID for your Xbox-enabled desktop app.".into());
    }
    let mut u = url::Url::parse(LOGIN).unwrap();
    u.query_pairs_mut().extend_pairs([
        ("client_id", id),
        ("response_type", "code"),
        ("response_mode", "query"),
        ("scope", if remember { KEEP_SCOPE } else { SCOPE }),
        ("redirect_uri", redirect),
        ("state", state),
        ("code_challenge", &challenge(verifier)),
        ("code_challenge_method", "S256"),
        ("prompt", "select_account"),
    ]);
    Ok(u)
}
fn callback(head: &str, state: &str, host: &str) -> Option<R<Secret<String>>> {
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split_ascii_whitespace();
    if first.next()? != "GET" {
        return None;
    }
    let q = first
        .next()?
        .strip_prefix(if host.starts_with("localhost:") {
            "/?"
        } else {
            "/callback?"
        })?;
    if first.next()? != "HTTP/1.1" || first.next().is_some() {
        return None;
    }
    let hosts: Vec<_> = lines
        .filter_map(|v| v.split_once(':'))
        .filter(|(k, _)| k.eq_ignore_ascii_case("host"))
        .map(|(_, v)| v.trim())
        .collect();
    if hosts != [host] {
        return None;
    }
    let mut st = None;
    let mut code = None;
    let mut rejected = None;
    for (k, v) in url::form_urlencoded::parse(q.as_bytes()) {
        match k.as_ref() {
            "state" => {
                if st.replace(v).is_some() {
                    return None;
                }
            }
            "code" => {
                if code.replace(Secret::new(v.into_owned())).is_some() {
                    return None;
                }
            }
            "error" => {
                if rejected.replace(v).is_some() {
                    return None;
                }
            }
            _ => (),
        }
    }
    if st?.as_ref() != state {
        return None;
    }
    if let Some(error) = rejected {
        return Some(Err(auth_error(&error).into()));
    }
    code.filter(|s| !s.is_empty() && s.len() < 8192).map(Ok)
}
fn receive(
    listener: TcpListener,
    state: &str,
    stop: &Stop,
    timeout: Duration,
    legacy: bool,
) -> R<Secret<String>> {
    let addr = listener.local_addr().map_err(|_| NETWORK)?;
    let host = if legacy {
        addr.to_string()
    } else {
        format!("localhost:{}", addr.port())
    };
    listener.set_nonblocking(true).map_err(|_| NETWORK)?;
    let start = Instant::now();
    while start.elapsed() < timeout {
        running(stop)?;
        let (mut stream, peer) = match listener.accept() {
            Ok(pair) => pair,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(65));
                continue;
            }
            _ => return Err(NETWORK.into()),
        };
        if !peer.ip().is_loopback() {
            continue;
        }
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_millis(600)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(600)));
        let mut data = Secret::new(vec![0u8; 16384]);
        let mut n = 0;
        let deadline = Instant::now() + Duration::from_secs(2);
        while n < data.len() && Instant::now() < deadline {
            let Ok(k) = stream.read(&mut data[n..]) else {
                break;
            };
            if k == 0 {
                break;
            }
            n += k;
            if data[..n].windows(4).any(|s| s == b"\r\n\r\n") {
                break;
            }
        }
        let outcome = std::str::from_utf8(&data[..n])
            .ok()
            .filter(|h| h.contains("\r\n\r\n"))
            .and_then(|h| callback(h, state, &host));
        let (status, msg) = if outcome.is_some() {
            (
                "200 OK",
                "Return to Achievement Labs Native to check sign-in. You can close this tab.",
            )
        } else {
            ("400 Bad Request", "Invalid sign-in callback.")
        };
        let _=write!(stream,"HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: text/plain\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'\r\nContent-Length: {}\r\n\r\n{msg}",msg.len());
        if let Some(result) = outcome {
            return result;
        }
    }
    Err("Sign-in timed out. Start a new sign-in.".into())
}
fn client() -> R<Client> {
    Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(6))
        .timeout(Duration::from_secs(18))
        .user_agent("AchievementLabsNative/0.5.0")
        .build()
        .map_err(|_| NETWORK.into())
}
fn auth_error(code: &str) -> &'static str {
    match code {
        "access_denied" => "Microsoft sign-in was declined. Check your account and the requested permissions.",
        "invalid_client" | "unauthorized_client" => "Microsoft rejected this app. Check the client ID, personal accounts and desktop platform.",
        "invalid_scope" => "Microsoft refused XboxLive.signin or offline access. Try once with automatic sign-in off.",
        "invalid_grant" => "Sign-in expired or the reply address did not match. Check the desktop redirect and try again.",
        "interaction_required" | "login_required" => "Microsoft requires an interactive sign-in. Finish it in your browser.",
        _ => "Microsoft could not complete sign-in. Check the registration and desktop redirect."
    }
}
fn response_with_meta(
    req: RequestBuilder,
    stage: &str,
    endpoint: &str,
    contract_version: Option<&str>,
) -> R<V> {
    let res = req.send().map_err(|_| {
        debug_log(&format!(
            "stage={stage} endpoint={endpoint} contract={} error=network",
            contract_version.unwrap_or("-")
        ));
        format!("{stage}. {NETWORK}")
    })?;
    let status = res.status().as_u16();
    debug_log(&format!(
        "stage={stage} endpoint={endpoint} contract={} status={status}",
        contract_version.unwrap_or("-")
    ));
    if status != 200 {
        if matches!(status, 400 | 401) && stage == "Microsoft sign-in" {
            let body: V = serde_json::from_reader(res.take(32 * 1024)).unwrap_or(V::Null);
            return Err(auth_error(body["error"].as_str().unwrap_or_default()).into());
        }
        let desc = match status {
            400 if stage == "Xbox read" => "Xbox rejected this data request. Your sign-in may still be valid.",
            400 => "Check the app registration and redirect URI.",
            401 => EXPIRED,
            403 => "Access denied. The app or account lacks permission for this resource.",
            404 => "This resource is unavailable.",
            429 => "Rate limit reached. Wait before trying again.",
            _ => "The service could not complete this request.",
        };
        return Err(format!("{stage} ({status}). {desc}"));
    }
    let limit = if endpoint.starts_with("titlehub.xboxlive.com/") {
        TITLEHUB_LIMIT
    } else {
        LIMIT
    };
    let mut bytes = Secret::new(Vec::new());
    res.take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| NETWORK)?;
    if bytes.len() > limit {
        return Err("Response too large.".into());
    }
    serde_json::from_slice(&bytes).map_err(|_| BAD.into())
}
fn response(req: RequestBuilder, stage: &str) -> R<V> {
    response_with_meta(req, stage, "-", None)
}
trait Wire {
    fn form(&self, url: &str, body: &[(&str, &str)]) -> R<V>;
    fn post(&self, url: &str, v: V) -> R<V>;
    fn get(&self, auth: &str, url: &str, version: &str) -> R<V>;
}
impl Wire for Client {
    fn form(&self, url: &str, body: &[(&str, &str)]) -> R<V> {
        let endpoint = url::Url::parse(url)
            .ok()
            .map(|u| format!("{}{}", u.host_str().unwrap_or("-"), u.path()))
            .unwrap_or_else(|| "-".into());
        response_with_meta(
            Client::post(self, url).form(body),
            "Microsoft sign-in",
            &endpoint,
            None,
        )
    }
    fn post(&self, url: &str, v: V) -> R<V> {
        let endpoint = url::Url::parse(url)
            .ok()
            .map(|u| format!("{}{}", u.host_str().unwrap_or("-"), u.path()))
            .unwrap_or_else(|| "-".into());
        response_with_meta(
            Client::post(self, url)
                .header("x-xbl-contract-version", "1")
                .json(&v),
            if url == XUSER {
                "Xbox sign-in"
            } else {
                "Xbox authorisation"
            },
            &endpoint,
            Some("1"),
        )
    }
    fn get(&self, auth: &str, url: &str, version: &str) -> R<V> {
        let mut hv = HeaderValue::from_str(auth).map_err(|_| BAD)?;
        hv.set_sensitive(true);
        let endpoint = url::Url::parse(url)
            .ok()
            .map(|u| format!("{}{}", u.host_str().unwrap_or("-"), u.path()))
            .unwrap_or_else(|| "-".into());
        response_with_meta(
            Client::get(self, url)
                .header(AUTHORIZATION, hv)
                .header("x-xbl-contract-version", version)
                .header("Accept", "application/json")
                .header("Accept-Language", locale()),
            "Xbox read",
            &endpoint,
            Some(version),
        )
    }
}
fn take(v: &mut V, k: &str) -> R<Secret<String>> {
    if let V::String(s) = v.get_mut(k).ok_or(BAD)?.take() {
        if !s.is_empty() {
            return Ok(Secret::new(s));
        }
    }
    Err(BAD.into())
}
fn name(v: &V) -> String {
    v.as_str()
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect()
}
fn scalar(v: &V) -> String {
    if v.is_string() {
        name(v)
    } else if v.is_number() || v.is_boolean() {
        v.to_string()
    } else {
        String::new()
    }
}
fn num(v: &V) -> Option<u32> {
    scalar(v).parse().ok()
}
fn number(v: &V) -> Option<String> {
    scalar(v)
        .parse::<u64>()
        .ok()
        .filter(|n| *n != 0)
        .map(|n| n.to_string())
}
fn prop(v: &V, key: &str) -> String {
    v["settings"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["id"] == key)
        .map(|s| scalar(&s["value"]))
        .unwrap_or_default()
}
// Display strings use scalar()/name() and are shortened to 200 characters.
// The EDS query identifies the image. Never truncate or re-encode that value.
pub(crate) fn profile_picture(user: &V) -> String {
    user["settings"].as_array().into_iter().flatten()
        .filter(|entry| entry["id"] == "GameDisplayPicRaw")
        .filter_map(|entry| entry["value"].as_str())
        .find(|raw| raw.len() <= crate::gamerpic::MAX_URL && !raw.trim().is_empty()
            && !raw.chars().any(char::is_control))
        .unwrap_or_default().to_owned()
}
pub(crate) fn parse_rfc3339_utc(s: &str) -> Option<SystemTime> {
    let s = s.trim().strip_suffix('Z')?;
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-');
    let year: i64 = d.next()?.parse().ok()?;
    let month: u32 = d.next()?.parse().ok()?;
    let day: u32 = d.next()?.parse().ok()?;
    if d.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => return None,
    };
    if day > max_day {
        return None;
    }
    let (hms, frac) = match time.split_once('.') {
        Some((h, f)) => (h, Some(f)),
        None => (time, None),
    };
    let mut t = hms.split(':');
    let hour: u64 = t.next()?.parse().ok()?;
    let min: u64 = t.next()?.parse().ok()?;
    let sec: u64 = t.next()?.parse().ok()?;
    if t.next().is_some() || hour > 23 || min > 59 || sec > 59 {
        return None;
    }
    // Howard Hinnant's days_from_civil (proleptic Gregorian calendar).
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400) as u64;
    let mp = u64::from(if month > 2 { month - 3 } else { month + 9 });
    let doy = (153 * mp + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    if days < 0 {
        return None;
    }
    let total_secs = (days as u64)
        .checked_mul(86_400)?
        .checked_add(hour * 3600 + min * 60 + sec)?;
    let nanos = if let Some(f) = frac {
        if f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let mut val = 0u32;
        let mut scale = 100_000_000u32;
        for b in f.bytes().take(9) {
            val += u32::from(b - b'0') * scale;
            scale /= 10;
        }
        val
    } else {
        0
    };
    SystemTime::UNIX_EPOCH.checked_add(Duration::new(total_secs, nanos))
}
pub struct Session {
    cred: Xbl3Credential,
    user_token: Secret<String>,
    uid: String,
    pub gamertag: String,
    pub score: String,
    pub(crate) picture: String,
    #[allow(dead_code)]
    created: Instant,
    sisu_authorized: bool,
}
impl Session {
    pub fn expired(&self) -> bool {
        !self.cred.is_usable(Duration::from_secs(120))
    }
    /// Matches C# `XboxTokenMaintenancePolicy`: refresh proactively before the
    /// XSTS credential approaches expiry or every 45 minutes so long sessions
    /// never suffer an unexpected ~1-hour disconnect.
    pub fn needs_refresh(&self, last_refresh: Instant) -> bool {
        self.expired()
            || last_refresh.elapsed() >= Duration::from_secs(45 * 60)
            || !self.cred.is_usable(Duration::from_secs(10 * 60))
    }
    pub fn xuid(&self) -> &str {
        &self.uid
    }
    pub fn auth_header(&self) -> Secret<String> {
        Secret::new(self.cred.header_value())
    }
}
pub fn check_local(id: &str, legacy: bool) -> R<String> {
    if !guid(id) {
        return Err(
            "Use the Application (client) ID from Overview in your own registration.".into(),
        );
    }
    let (listener, redirect) = listen(legacy)?;
    // No browser, client credentials or network traffic during this local-only check.
    let _ = login_url(id, "test", "test", &redirect, false)?;
    drop(listener);
    Ok("ID format and local return port are OK. Only Microsoft can confirm Xbox access.".into())
}
fn listen(legacy: bool) -> R<(TcpListener, String)> {
    let l = TcpListener::bind(if legacy {
        "127.0.0.1:53697"
    } else {
        "127.0.0.1:0"
    })
    .map_err(|_| "Local sign-in port unavailable. Close other sign-in attempts.")?;
    let redirect = if legacy {
        CALLBACK.to_owned()
    } else {
        format!(
            "http://localhost:{}",
            l.local_addr().map_err(|_| NETWORK)?.port()
        )
    };
    Ok((l, redirect))
}
pub struct Login {
    pub session: Session,
    pub previous: String,
    pub protected: Option<String>,
    pub requested: bool,
    pub renewal: Option<Saved>,
}
fn verified(
    app: &str,
    session: Session,
    method: Option<Method>,
    persist: bool,
    previous: String,
    expected: Option<&str>,
    requested: bool,
) -> R<Login> {
    if expected.is_some_and(|user| user != session.uid) {
        return Err(
            "Xbox account changed. Automatic sign-in stopped. Forget the saved account to switch."
                .into(),
        );
    }
    let renewal = method.map(|method| Saved {
        app: app.to_owned(),
        user: session.uid.clone(),
        method,
    });
    let protected = if persist {
        renewal.as_ref().map(remember::seal).transpose()?
    } else {
        None
    };
    Ok(Login {
        session,
        previous,
        protected,
        requested,
        renewal,
    })
}
pub fn sign_in(id: &str, legacy: bool, hwnd: Option<isize>, keep: bool, stop: &Stop) -> R<Login> {
    if let Some(hwnd) = hwnd {
        let (access, account) = wam::request(id, wam::Mode::Choose(hwnd), stop)?;
        let c = client()?;
        let rps_prefix = if is_xbox_app_client(id) { "t" } else { "d" };
        let session = xbox_profile(&c, access, rps_prefix, stop)?;
        return verified(
            id,
            session,
            Some(Method::Windows(account)),
            keep,
            String::new(),
            None,
            keep,
        );
    }
    let verifier = Secret::new(random());
    let state = random();
    let (listener, redirect) = listen(legacy)?;
    let url = login_url(id, &state, &verifier, &redirect, keep)?;
    running(stop)?;
    webbrowser::open(url.as_str()).map_err(|_| "Could not open your default browser.")?;
    let code = receive(listener, &state, stop, Duration::from_secs(180), legacy)?;
    let (session, renewal) = exchange(&client()?, id, &code, &verifier, stop, &redirect)?;
    verified(id, session, renewal, keep, String::new(), None, keep)
}
pub fn reconnect(app: &str, previous: String, stop: &Stop) -> R<Login> {
    let c = client()?;
    restore(&c, app, previous, stop, |id| {
        wam::request(app, wam::Mode::Silent(id), stop).map(|p| p.0)
    })
}
pub fn renew_session(
    saved: Saved,
    previous_blob: Option<String>,
    stop: &Stop,
) -> R<Login> {
    let c = client()?;
    let app = saved.app.clone();
    if let Some(prev) = previous_blob.filter(|s| !s.is_empty()) {
        return restore(&c, &app, prev, stop, |id| {
            wam::request(&app, wam::Mode::Silent(id), stop).map(|p| p.0)
        });
    }
    restore_saved(&c, saved, false, String::new(), stop, |id| {
        wam::request(&app, wam::Mode::Silent(id), stop).map(|p| p.0)
    })
}
fn restore(
    w: &impl Wire,
    app: &str,
    previous: String,
    stop: &Stop,
    silent: impl FnOnce(&str) -> R<Secret<String>>,
) -> R<Login> {
    running(stop)?;
    let saved = remember::open(&previous, app)?;
    restore_saved(w, saved, true, previous, stop, silent)
}
fn restore_saved(
    w: &impl Wire,
    saved: Saved,
    persist: bool,
    previous: String,
    stop: &Stop,
    silent: impl FnOnce(&str) -> R<Secret<String>>,
) -> R<Login> {
    running(stop)?;
    let app = saved.app.clone();
    let expected_user = saved.user.clone();
    let (access, rotated, rps_prefix) = match &saved.method {
        Method::Windows(account) => {
            let prefix = if is_xbox_app_client(&app) { "t" } else { "d" };
            (silent(account)?, None, prefix)
        }
        Method::Browser(refresh) => {
            let mut m = w.form(
                TOKEN,
                &[
                    ("client_id", app.as_str()),
                    ("grant_type", "refresh_token"),
                    ("refresh_token", refresh),
                    ("scope", KEEP_SCOPE),
                ],
            )?;
            (take(&mut m, "access_token")?, renewal(&mut m), "d")
        }
    };
    let profile = xbox_profile(w, access, rps_prefix, stop)?;
    verified(
        &app,
        profile,
        Some(rotated.unwrap_or(saved.method)),
        persist,
        previous,
        Some(&expected_user),
        persist,
    )
}
fn renewal(m: &mut V) -> Option<Method> {
    let mut refresh = take(m, "refresh_token").ok()?;
    Some(Method::Browser(std::mem::take(&mut *refresh)))
}
fn exchange(
    w: &impl Wire,
    id: &str,
    code: &str,
    verifier: &str,
    stop: &Stop,
    redirect: &str,
) -> R<(Session, Option<Method>)> {
    running(stop)?;
    let mut m = w.form(
        TOKEN,
        &[
            ("client_id", id),
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect),
            ("code_verifier", verifier),
        ],
    )?;
    let access = take(&mut m, "access_token")?;
    let refresh = renewal(&mut m);
    Ok((xbox_profile(w, access, "d", stop)?, refresh))
}
fn xbox_profile(
    w: &impl Wire,
    access: Secret<String>,
    rps_prefix: &str,
    stop: &Stop,
) -> R<Session> {
    running(stop)?;
    let rps = if rps_prefix == "t" && access.starts_with("t=") {
        Secret::new(access.to_string())
    } else {
        Secret::new(format!("{rps_prefix}={}", &*access))
    };
    let mut x = w.post(
        XUSER,
        json!({"Properties":{"AuthMethod":"RPS","SiteName":"user.auth.xboxlive.com","RpsTicket":rps.as_str()},"RelyingParty":"http://auth.xboxlive.com","TokenType":"JWT"}),
    )?;
    drop(rps);
    drop(access);
    let ticket = take(&mut x, "Token")?;
    running(stop)?;
    let mut auth = w.post(
        XSTS,
        json!({"Properties":{"SandboxId":"RETAIL","UserTokens":[ticket.as_str()]},"RelyingParty":XSTS_LIVE_RP,"TokenType":"JWT"}),
    )?;
    let mut jwt = take(&mut auth, "Token")?;
    let claims = &auth["DisplayClaims"]["xui"][0];
    let uhs = claims["uhs"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
        .ok_or(BAD)?;
    let not_after = auth["NotAfter"]
        .as_str()
        .and_then(parse_rfc3339_utc)
        .unwrap_or_else(|| SystemTime::now() + Duration::from_secs(3600));
    let cred = Xbl3Credential {
        uhs: uhs.to_owned(),
        not_after,
        token: std::mem::take(&mut *jwt),
    };
    let header = Secret::new(cred.header_value());
    running(stop)?;
    let me = w.get(&header, PROFILE, "2")?;
    drop(header);
    let user = &me["profileUsers"][0];
    let uid = number(&user["id"]).ok_or(BAD)?;
    if !claims["xid"].is_null() && number(&claims["xid"]).as_ref() != Some(&uid) {
        return Err("Xbox identity mismatch. Sign-in stopped.".into());
    }
    let gamertag = prop(user, "Gamertag");
    if gamertag.is_empty() {
        return Err("Xbox profile did not return a gamertag.".into());
    }
    Ok(Session {
        cred,
        user_token: ticket,
        uid,
        gamertag,
        score: prop(user, "Gamerscore"),
        picture: profile_picture(user),
        created: Instant::now(),
        sisu_authorized: false,
    })
}

fn random_uuid() -> String {
    let mut b = [0u8; 16];
    OsRng.fill_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

fn build_xbox_signature_payload(
    windows_ts: u64,
    req_uri: &str,
    token: &str,
    body: &str,
) -> R<Vec<u8>> {
    let parsed = url::Url::parse(req_uri).map_err(|_| BAD)?;
    let path_and_query = match parsed.query() {
        Some(q) => format!("{}?{q}", parsed.path()),
        None => parsed.path().to_owned(),
    };
    let mut bytes = Vec::with_capacity(
        4 + 1 + 8 + 1 + 4 + 1 + path_and_query.len() + 1 + token.len() + 1 + body.len() + 1,
    );
    bytes.extend_from_slice(&1u32.to_be_bytes());
    bytes.push(0);
    bytes.extend_from_slice(&windows_ts.to_be_bytes());
    bytes.push(0);
    bytes.extend_from_slice(b"POST\0");
    bytes.extend_from_slice(path_and_query.as_bytes());
    bytes.push(0);
    bytes.extend_from_slice(token.as_bytes());
    bytes.push(0);
    bytes.extend_from_slice(body.as_bytes());
    bytes.push(0);
    Ok(bytes)
}

/// Ephemeral ECDSA P-256 Proof-of-Possession signer via Windows CNG (`BCrypt`),
/// matching `XboxRequestSigner` + `ECDCertificatePopCryptoProvider` in the C# reference.
struct XboxRequestSigner {
    alg: windows::Win32::Security::Cryptography::BCRYPT_ALG_HANDLE,
    key: windows::Win32::Security::Cryptography::BCRYPT_KEY_HANDLE,
    proof_key: V,
}

impl Drop for XboxRequestSigner {
    fn drop(&mut self) {
        use windows::Win32::Security::Cryptography::{
            BCryptCloseAlgorithmProvider, BCryptDestroyKey,
        };
        unsafe {
            if !self.key.is_invalid() {
                let _ = BCryptDestroyKey(self.key);
            }
            if !self.alg.is_invalid() {
                let _ = BCryptCloseAlgorithmProvider(self.alg, 0);
            }
        }
    }
}

impl XboxRequestSigner {
    fn new() -> R<Self> {
        use windows::Win32::Security::Cryptography::{
            BCryptExportKey, BCryptFinalizeKeyPair, BCryptGenerateKeyPair,
            BCryptOpenAlgorithmProvider, BCRYPT_ALG_HANDLE, BCRYPT_ECCPUBLIC_BLOB,
            BCRYPT_ECDSA_P256_ALGORITHM, BCRYPT_KEY_HANDLE, BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS,
        };
        let mut alg = BCRYPT_ALG_HANDLE::default();
        let st = unsafe {
            BCryptOpenAlgorithmProvider(
                &mut alg,
                BCRYPT_ECDSA_P256_ALGORITHM,
                None,
                BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0),
            )
        };
        if st.is_err() {
            return Err("Windows CNG ECDSA P-256 provider unavailable.".into());
        }
        let mut key = BCRYPT_KEY_HANDLE::default();
        let mut holder = Self {
            alg,
            key,
            proof_key: V::Null,
        };
        let st = unsafe { BCryptGenerateKeyPair(holder.alg, &mut key, 256, 0) };
        if st.is_err() {
            return Err("Windows CNG failed to generate ECDSA P-256 key.".into());
        }
        holder.key = key;
        let st = unsafe { BCryptFinalizeKeyPair(holder.key, 0) };
        if st.is_err() {
            return Err("Windows CNG failed to finalize ECDSA P-256 key.".into());
        }
        let mut blob_len = 0u32;
        let st = unsafe {
            BCryptExportKey(
                holder.key,
                None,
                BCRYPT_ECCPUBLIC_BLOB,
                None,
                &mut blob_len,
                0,
            )
        };
        if st.is_err() || blob_len < 72 {
            return Err("Windows CNG failed to size ECDSA P-256 public key.".into());
        }
        let mut blob = vec![0u8; blob_len as usize];
        let mut written = 0u32;
        let st = unsafe {
            BCryptExportKey(
                holder.key,
                None,
                BCRYPT_ECCPUBLIC_BLOB,
                Some(&mut blob),
                &mut written,
                0,
            )
        };
        if st.is_err() || written < 72 {
            return Err("Windows CNG failed to export ECDSA P-256 public key.".into());
        }
        let cb_key = u32::from_le_bytes([blob[4], blob[5], blob[6], blob[7]]) as usize;
        if cb_key != 32 || (written as usize) < 8 + 2 * cb_key {
            return Err("Unexpected ECDSA P-256 public key blob size.".into());
        }
        let x = &blob[8..8 + cb_key];
        let y = &blob[8 + cb_key..8 + 2 * cb_key];
        holder.proof_key = json!({
            "use": "sig",
            "alg": "ES256",
            "kty": "EC",
            "crv": "P-256",
            "x": B64.encode(x),
            "y": B64.encode(y)
        });
        Ok(holder)
    }

    fn proof_key(&self) -> &V {
        &self.proof_key
    }

    fn sign_bytes(&self, payload: &[u8]) -> R<Vec<u8>> {
        use windows::Win32::Security::Cryptography::{BCryptSignHash, BCRYPT_FLAGS};
        let digest = Sha256::digest(payload);
        let mut sig_len = 0u32;
        let st = unsafe {
            BCryptSignHash(
                self.key,
                None,
                &digest,
                None,
                &mut sig_len,
                BCRYPT_FLAGS(0),
            )
        };
        if st.is_err() || sig_len == 0 {
            return Err("Windows CNG failed to size ECDSA signature.".into());
        }
        let mut sig = vec![0u8; sig_len as usize];
        let mut written = 0u32;
        let st = unsafe {
            BCryptSignHash(
                self.key,
                None,
                &digest,
                Some(&mut sig),
                &mut written,
                BCRYPT_FLAGS(0),
            )
        };
        if st.is_err() || written != sig_len {
            return Err("Windows CNG failed to sign Xbox request.".into());
        }
        Ok(sig)
    }

    fn sign_request(&self, req_uri: &str, token: &str, body: &str) -> R<String> {
        let unix = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        let windows_ts = (unix.as_secs() + 11_644_473_600u64) * 10_000_000u64
            + u64::from(unix.subsec_nanos() / 100);
        let payload = build_xbox_signature_payload(windows_ts, req_uri, token, body)?;
        let sig = self.sign_bytes(&payload)?;
        let mut header = Vec::with_capacity(12 + sig.len());
        header.extend_from_slice(&1u32.to_be_bytes());
        header.extend_from_slice(&windows_ts.to_be_bytes());
        header.extend_from_slice(&sig);
        Ok(base64::engine::general_purpose::STANDARD.encode(header))
    }

    #[cfg(test)]
    fn verify_bytes(&self, payload: &[u8], sig: &[u8]) -> bool {
        use windows::Win32::Security::Cryptography::{BCryptVerifySignature, BCRYPT_FLAGS};
        let digest = Sha256::digest(payload);
        let st = unsafe {
            BCryptVerifySignature(self.key, None, &digest, sig, BCRYPT_FLAGS(0))
        };
        st.is_ok()
    }
}

fn post_xbox_auth_json(
    c: &Client,
    signer: Option<&XboxRequestSigner>,
    url: &str,
    contract: &str,
    body: &V,
) -> R<V> {
    let body_str = serde_json::to_string(body).map_err(|_| BAD)?;
    let path = url::Url::parse(url)
        .ok()
        .map(|u| format!("{}{}", u.host_str().unwrap_or("-"), u.path()))
        .unwrap_or_else(|| url.to_owned());
    let mut req = c
        .post(url)
        .header("x-xbl-contract-version", contract)
        .header("Accept", "application/json")
        .header("Content-Type", "application/json; charset=utf-8");
    if let Some(s) = signer {
        let sig = s.sign_request(url, "", &body_str)?;
        req = req.header("Signature", sig);
    }
    let res = req.body(body_str).send().map_err(|_| format!("{path}: {NETWORK}"))?;
    let status = res.status().as_u16();
    let xerr = res
        .headers()
        .get("X-Err")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let text = res.text().unwrap_or_default();
    if !(200..=299).contains(&status) {
        let snippet = summarize_http_body(&text);
        let xerr_part = xerr
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|s| format!(" X-Err={s}"))
            .unwrap_or_default();
        debug_log(&format!(
            "stage=xbox-auth signed={} url={path} contract={contract} status={status}{xerr_part} body={snippet}",
            signer.is_some()
        ));
        return Err(if snippet.is_empty() {
            format!("{path} HTTP {status}{xerr_part}")
        } else {
            format!("{path} HTTP {status}{xerr_part}: {snippet}")
        });
    }
    serde_json::from_str(&text).map_err(|_| format!("{path}: invalid JSON response"))
}

fn signed_post_json(
    c: &Client,
    signer: &XboxRequestSigner,
    url: &str,
    contract: &str,
    body: &V,
) -> R<V> {
    post_xbox_auth_json(c, Some(signer), url, contract, body)
}

fn post_json_contract(c: &Client, url: &str, contract: &str, body: &V) -> R<V> {
    post_xbox_auth_json(c, None, url, contract, body)
}

fn request_device_token_pop(c: &Client, signer: &XboxRequestSigner) -> R<Secret<String>> {
    let mut dev = signed_post_json(
        c,
        signer,
        XDEVICE,
        "1",
        &json!({
            "RelyingParty": "http://auth.xboxlive.com",
            "TokenType": "JWT",
            "Properties": {
                "AuthMethod": "ProofOfPossession",
                "Id": format!("{{{}}}", random_uuid()),
                "DeviceType": "Win32",
                "Version": "0.0.0",
                "ProofKey": signer.proof_key(),
                "SerialNumber": format!("{{{}}}", random_uuid())
            }
        }),
    )?;
    Ok(Secret::new(extract_xsts_token(&mut dev)?))
}

fn request_device_token_rps(
    c: &Client,
    signer: &XboxRequestSigner,
    rps_ticket: &str,
) -> R<Secret<String>> {
    let mut dev = signed_post_json(
        c,
        signer,
        XDEVICE,
        "2",
        &json!({
            "RelyingParty": "http://auth.xboxlive.com",
            "TokenType": "JWT",
            "Properties": {
                "AuthMethod": "RPS",
                "SiteName": "user.auth.xboxlive.com",
                "RpsTicket": rps_ticket,
                "Version": "10.0.22621.0",
                "ProofKey": signer.proof_key()
            }
        }),
    )?;
    Ok(Secret::new(extract_xsts_token(&mut dev)?))
}

fn format_rps_ticket(access: &str, rps_prefix: &str) -> Secret<String> {
    if rps_prefix == "t" && access.starts_with("t=") {
        Secret::new(access.to_owned())
    } else if rps_prefix == "d" && access.starts_with("d=") {
        Secret::new(access.to_owned())
    } else {
        Secret::new(format!("{rps_prefix}={access}"))
    }
}

fn build_title_authenticate_body(device_token: &str, rps_ticket: &str, proof_key: &V) -> V {
    json!({
        "RelyingParty": "http://auth.xboxlive.com",
        "TokenType": "JWT",
        "Properties": {
            "AuthMethod": "RPS",
            "DeviceToken": device_token,
            "RpsTicket": rps_ticket,
            "SiteName": "user.auth.xboxlive.com",
            "ProofKey": proof_key
        }
    })
}

fn title_authenticate(
    c: &Client,
    signer: &XboxRequestSigner,
    device_token: &str,
    rps_ticket: &str,
) -> R<Secret<String>> {
    let mut v = signed_post_json(
        c,
        signer,
        XTITLE,
        "1",
        &build_title_authenticate_body(device_token, rps_ticket, &signer.proof_key()),
    )?;
    Ok(Secret::new(extract_xsts_token(&mut v)?))
}

fn sisu_authorize(
    c: &Client,
    signer: &XboxRequestSigner,
    rps_ticket: &str,
    app_id: &str,
    device_token: &str,
    relying_party: &str,
) -> R<V> {
    let access_token = if rps_ticket.starts_with("t=") || rps_ticket.starts_with("d=") {
        rps_ticket.to_owned()
    } else {
        format!("t={rps_ticket}")
    };
    signed_post_json(
        c,
        signer,
        XSISU,
        "1",
        &json!({
            "AccessToken": access_token,
            "AppId": app_id,
            "DeviceToken": device_token,
            "Sandbox": "RETAIL",
            "UseModernGamertag": true,
            "SiteName": "user.auth.xboxlive.com",
            "RelyingParty": relying_party,
            "ProofKey": signer.proof_key()
        }),
    )
}

fn parse_xbl_credential_from_auth(
    auth: &mut V,
    require_future_expiry: bool,
) -> R<(Xbl3Credential, String)> {
    let claim = extract_xui_claim(auth)?.clone();
    let uhs = claim["uhs"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
        .ok_or(BAD)?
        .to_owned();
    let xid = claim["xid"].as_str().unwrap_or_default().to_owned();
    let not_after = match auth["NotAfter"].as_str().and_then(parse_rfc3339_utc) {
        Some(exp) if !require_future_expiry || exp > SystemTime::now() + Duration::from_secs(60) => {
            exp
        }
        Some(_) => {
            return Err("Event-token expiry is missing or too soon; existing token retained.".into())
        }
        None if require_future_expiry => {
            return Err("Event-token expiry is missing or too soon; existing token retained.".into())
        }
        None => SystemTime::now() + Duration::from_secs(3600),
    };
    let token = extract_xsts_token(auth)?;
    Ok((
        Xbl3Credential {
            uhs,
            not_after,
            token,
        },
        xid,
    ))
}

pub(crate) struct SandboxAuth {
    pub cred: Xbl3Credential,
    pub xuid: String,
    pub source: &'static str,
    pub sandbox: String,
}

fn sandbox_auth_matches_session(auth: &SandboxAuth, session_xuid: &str, session_auth: &str) -> bool {
    if !auth.xuid.is_empty() {
        auth.xuid == session_xuid
    } else {
        !event_token_is_different_user(&auth.cred.header_value(), session_auth)
    }
}

/// Extracts an `XBL3.0 x=<uhs>;<token>` authorization string starting at byte 0 of `slice`,
/// matching `XboxPcAppAuthorizationReader.ExtractAuthorization` in the C# reference.
fn extract_xbl_authorization(slice: &[u8]) -> Option<String> {
    const PREFIX: &[u8] = b"XBL3.0 x=";
    if !slice.starts_with(PREFIX) {
        return None;
    }
    let limit = slice.len().min(10_000);
    let rest = &slice[PREFIX.len()..limit];
    let rel_sep = rest.iter().position(|&b| b == b';')?;
    if rel_sep == 0 {
        return None;
    }
    if !rest[..rel_sep].iter().all(|&b| (b'!'..=b'~').contains(&b)) {
        return None;
    }
    let sep = PREFIX.len() + rel_sep;
    let mut j = sep + 1;
    while j < limit {
        let b = slice[j];
        if !(b'!'..=b'~').contains(&b) || b == b'"' || b == b';' {
            break;
        }
        j += 1;
    }
    if j <= sep + 1 {
        return None;
    }
    std::str::from_utf8(&slice[..j]).ok().map(str::to_owned)
}

/// Ranks `XBL3.0 x=...` authorization candidates matching `XboxPcAppAuthorizationReader.SelectCandidates`.
fn select_xbox_pc_app_candidates(values: Vec<String>) -> Vec<String> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for raw in values {
        if let Some(extracted) = extract_xbl_authorization(raw.as_bytes()) {
            *counts.entry(extracted).or_insert(0) += 1;
        }
    }
    let mut ranked: Vec<(String, usize, Option<SystemTime>)> = counts
        .into_iter()
        .filter_map(|(val, count)| {
            let check = validate_event_token(&val);
            check.valid.then_some((val, count, check.expires_at))
        })
        .collect();
    ranked.sort_by(|a, b| {
        (b.1 > 3)
            .cmp(&(a.1 > 3))
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.0.cmp(&b.0))
    });
    ranked.into_iter().take(8).map(|(val, _, _)| val).collect()
}

fn find_xbox_pc_app_pids() -> Vec<u32> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::ProcessStatus::EnumProcesses;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    const TARGETS: &[&str] = &["xboxpcapp.exe", "xboxpcappce.exe", "xboxpcappft.exe"];
    let mut pids = vec![0u32; 4096];
    let mut bytes_returned = 0u32;
    let ok = unsafe {
        EnumProcesses(
            pids.as_mut_ptr(),
            (pids.len() * std::mem::size_of::<u32>()) as u32,
            &mut bytes_returned,
        )
    };
    if ok == 0 {
        return Vec::new();
    }
    let count = (bytes_returned as usize) / std::mem::size_of::<u32>();
    let mut found = Vec::new();
    let mut name_buf = vec![0u16; 512];
    for &pid in &pids[..count] {
        if pid == 0 {
            continue;
        }
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            continue;
        }
        let mut len = name_buf.len() as u32;
        let got = unsafe { QueryFullProcessImageNameW(handle, 0, name_buf.as_mut_ptr(), &mut len) };
        unsafe { CloseHandle(handle) };
        if got == 0 || len == 0 {
            continue;
        }
        let path = String::from_utf16_lossy(&name_buf[..len as usize]);
        let base = path
            .rsplit(|c| c == '\\' || c == '/')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if TARGETS.contains(&base.as_str()) {
            found.push(pid);
        }
    }
    found
}

fn scan_process_xbl_tokens(pid: u32, stop: &Stop) -> Vec<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Memory::{
        VirtualQueryEx, MEMORY_BASIC_INFORMATION, MEM_COMMIT, PAGE_EXECUTE_READWRITE,
        PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READWRITE, PAGE_WRITECOPY,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
    };
    extern "system" {
        fn ReadProcessMemory(
            hprocess: HANDLE,
            lpbaseaddress: *const std::ffi::c_void,
            lpbuffer: *mut std::ffi::c_void,
            nsize: usize,
            lpnumberofbytesread: *mut usize,
        ) -> i32;
    }
    const NEEDLE: &[u8] = b"XBL3.0 x=";
    const CHUNK_SIZE: usize = 2 * 1024 * 1024;
    const OVERLAP: usize = 10_000;
    const MAX_SCANNED_BYTES: usize = 1024 * 1024 * 1024;

    let handle = unsafe { OpenProcess(PROCESS_VM_READ | PROCESS_QUERY_INFORMATION, 0, pid) };
    if handle.is_null() {
        return Vec::new();
    }
    let mut raw_hits: Vec<String> = Vec::new();
    let mut addr: usize = 0;
    let mut total_scanned: usize = 0;
    let mut buf = vec![0u8; CHUNK_SIZE + OVERLAP];
    while total_scanned < MAX_SCANNED_BYTES && !stop.load(Ordering::Acquire) {
        let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let queried = unsafe {
            VirtualQueryEx(
                handle,
                addr as *const std::ffi::c_void,
                &mut mbi,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if queried == 0 || mbi.RegionSize == 0 {
            break;
        }
        let region_base = mbi.BaseAddress as usize;
        let region_size = mbi.RegionSize;
        let next_addr = match region_base.checked_add(region_size) {
            Some(n) if n > addr => n,
            _ => break,
        };
        let base_prot = mbi.Protect & 0xFF;
        let writable = matches!(
            base_prot,
            PAGE_READWRITE | PAGE_EXECUTE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_WRITECOPY
        );
        let readable = mbi.State == MEM_COMMIT
            && writable
            && (mbi.Protect & (PAGE_GUARD | PAGE_NOACCESS)) == 0;
        if readable {
            let mut offset = 0usize;
            while offset < region_size
                && total_scanned < MAX_SCANNED_BYTES
                && !stop.load(Ordering::Acquire)
            {
                let to_read = (region_size - offset).min(CHUNK_SIZE + OVERLAP);
                let mut bytes_read = 0usize;
                let ok = unsafe {
                    ReadProcessMemory(
                        handle,
                        (region_base + offset) as *const std::ffi::c_void,
                        buf.as_mut_ptr() as *mut std::ffi::c_void,
                        to_read,
                        &mut bytes_read,
                    )
                };
                if ok != 0 && bytes_read >= NEEDLE.len() {
                    let window = &buf[..bytes_read];
                    let search_end = if offset + bytes_read < region_size && bytes_read > OVERLAP {
                        bytes_read - OVERLAP + NEEDLE.len()
                    } else {
                        bytes_read
                    };
                    let mut pos = 0usize;
                    while pos + NEEDLE.len() <= search_end {
                        if let Some(rel) = window[pos..search_end]
                            .windows(NEEDLE.len())
                            .position(|w| w == NEEDLE)
                        {
                            let hit = pos + rel;
                            if let Some(tok) = extract_xbl_authorization(&window[hit..]) {
                                raw_hits.push(tok);
                            }
                            pos = hit + NEEDLE.len();
                        } else {
                            break;
                        }
                    }
                    total_scanned += bytes_read.min(CHUNK_SIZE);
                }
                if offset + to_read >= region_size {
                    break;
                }
                offset += CHUNK_SIZE;
            }
        }
        addr = next_addr;
    }
    unsafe { CloseHandle(handle) };
    select_xbox_pc_app_candidates(raw_hits)
}

/// Reads and profile-validates a live `XBL3.0 x=...` authorization token from the running
/// Xbox PC App (`XboxPcApp`, `XboxPcAppCE`, `XboxPcAppFT`), matching
/// `XboxPcAppAuthorizationReader.TryReadValidatedSessionAsync` in the C# reference.
fn read_xbox_pc_app_auth(
    c: &Client,
    expected_xuid: &str,
    exclude_auth: Option<&str>,
    stop: &Stop,
) -> R<SandboxAuth> {
    running(stop)?;
    if expected_xuid.parse::<u64>().is_err() {
        return Err("invalid expected XUID".into());
    }
    let pids = find_xbox_pc_app_pids();
    if pids.is_empty() {
        return Err("XboxPcApp not running".into());
    }
    let mut saw_candidates = 0usize;
    let mut saw_excluded = false;
    for pid in pids {
        running(stop)?;
        let candidates = scan_process_xbl_tokens(pid, stop);
        saw_candidates += candidates.len();
        for cand in candidates {
            running(stop)?;
            if exclude_auth == Some(cand.as_str()) {
                saw_excluded = true;
                continue;
            }
            let Ok(profile) = Wire::get(c, &cand, PROFILE_TAG, "2") else {
                continue;
            };
            let Some(users) = profile["profileUsers"].as_array() else {
                continue;
            };
            if users.len() != 1 || number(&users[0]["id"]).as_deref() != Some(expected_xuid) {
                continue;
            }
            let Some(uhs) = event_token_user_hash(&cand) else {
                continue;
            };
            let Some(semi) = cand.find(';') else {
                continue;
            };
            let token = cand[semi + 1..].to_owned();
            if token.is_empty() {
                continue;
            }
            let not_after = validate_event_token(&cand)
                .expires_at
                .unwrap_or_else(|| SystemTime::now() + Duration::from_secs(3600));
            debug_log(&format!(
                "stage=xbox-pc-app-auth pid={pid} validated=true candidates={saw_candidates}"
            ));
            return Ok(SandboxAuth {
                cred: Xbl3Credential {
                    uhs,
                    not_after,
                    token,
                },
                xuid: expected_xuid.to_owned(),
                source: "xbox-pc-app",
                sandbox: "RETAIL".into(),
            });
        }
    }
    if saw_excluded {
        Err("XboxPcApp token already tried".into())
    } else if saw_candidates == 0 {
        Err("no XBL3.0 token found in XboxPcApp".into())
    } else {
        Err("no XboxPcApp token matched active account".into())
    }
}

/// Acquires a Device-bound (and Title-bound when supported) XSTS credential
/// (`http://xboxlive.com` or `http://events.xboxlive.com`) matching
/// `WamEventTokens.cs` (RPS device v2 -> user v2 -> unsigned XSTS v2) and
/// `NativeEventTokens.cs` (PoP device v1 -> user v1 -> unsigned XSTS v1).
fn acquire_device_bound_xsts(
    c: &Client,
    access: &str,
    rps_prefix: &str,
    app_id: &str,
    expected_xuid: &str,
    relying_party: &str,
    stop: &Stop,
) -> R<SandboxAuth> {
    running(stop)?;
    if expected_xuid.parse::<u64>().is_err() || access.trim().is_empty() {
        return Err("Sign in with Microsoft before acquiring Xbox authorization.".into());
    }
    let signer = XboxRequestSigner::new()?;
    let rps = format_rps_ticket(access, rps_prefix);
    let wam_rps_flow = is_xbox_app_client(app_id) && rps_prefix == "t";
    let (primary_device_token, primary_contract, pop_device_token) = if wam_rps_flow {
        // Matches WamEventTokens.cs: signed RPS device token on contract v2, with PoP v1 fallback.
        match request_device_token_rps(c, &signer, &rps) {
            Ok(rps_dev) => (rps_dev, "2", None),
            Err(rps_err) => {
                let pop_dev = request_device_token_pop(c, &signer).map_err(|pop_err| {
                    format!("device auth failed (rps:{rps_err}; pop:{pop_err})")
                })?;
                let pop_copy = Secret::new(pop_dev.to_string());
                (pop_dev, "1", Some(pop_copy))
            }
        }
    } else {
        // Matches NativeEventTokens.cs: signed PoP device token on contract v1, with RPS v2 fallback.
        match request_device_token_pop(c, &signer) {
            Ok(pop_dev) => {
                let pop_copy = Secret::new(pop_dev.to_string());
                (pop_dev, "1", Some(pop_copy))
            }
            Err(pop_err) => {
                let rps_dev = request_device_token_rps(c, &signer, &rps).map_err(|rps_err| {
                    format!("device auth failed (pop:{pop_err}; rps:{rps_err})")
                })?;
                (rps_dev, "2", None)
            }
        }
    };
    running(stop)?;
    let require_expiry = relying_party == XSTS_EVENTS_RP;

    // Only attempt SISU authorize when we have a PoP device token and are not on the WAM
    // Xbox PC app MBI_SSL flow (WAM MBI_SSL tickets are RPS compact tickets, not SISU OAuth
    // tokens, so sisu.xboxlive.com/authorize returns HTTP 401; WamEventTokens.cs uses
    // device/authenticate + user/authenticate + xsts/authorize instead).
    if is_xbox_app_client(app_id) && !wam_rps_flow {
        if let Some(ref pop_dev) = pop_device_token {
            match sisu_authorize(c, &signer, &rps, app_id, pop_dev, relying_party) {
                Ok(mut sisu) => {
                    let sandbox = sisu["Sandbox"].as_str().unwrap_or("RETAIL").to_owned();
                    if let Some(mut auth_tok) =
                        sisu.get_mut("AuthorizationToken").map(std::mem::take)
                    {
                        if let Ok((cred, xid)) =
                            parse_xbl_credential_from_auth(&mut auth_tok, require_expiry)
                        {
                            let mut xuid_ok = !xid.is_empty() && xid == expected_xuid;
                            if !xuid_ok && relying_party == XSTS_LIVE_RP {
                                let hdr = Secret::new(cred.header_value());
                                if let Ok(profile) = Wire::get(c, &hdr, PROFILE_TAG, "2") {
                                    if let Some(users) = profile["profileUsers"].as_array() {
                                        xuid_ok = users.len() == 1
                                            && number(&users[0]["id"]).as_deref()
                                                == Some(expected_xuid);
                                    }
                                }
                            }
                            if xuid_ok {
                                debug_log(&format!(
                                    "stage=device-bound-xsts source=sisu sandbox={sandbox} rp={relying_party}"
                                ));
                                return Ok(SandboxAuth {
                                    cred,
                                    xuid: expected_xuid.to_owned(),
                                    source: "sisu",
                                    sandbox,
                                });
                            }
                        }
                    }
                    debug_log(&format!(
                        "stage=device-bound-xsts source=sisu status=unusable-or-mismatch rp={relying_party}"
                    ));
                }
                Err(e) => {
                    debug_log(&format!(
                        "stage=device-bound-xsts source=sisu err={e} rp={relying_party}"
                    ));
                }
            }
        }
    }

    // Core path matching WamEventTokens.cs (contract v2) and NativeEventTokens.cs (contract v1):
    // unsigned user/authenticate -> optional signed title/authenticate (non-WAM PoP only)
    // -> xsts/authorize(SandboxId=RETAIL, UserTokens, DeviceToken[, TitleToken]).
    let mut user = post_json_contract(
        c,
        XUSER,
        primary_contract,
        &json!({
            "RelyingParty": "http://auth.xboxlive.com",
            "TokenType": "JWT",
            "Properties": {
                "AuthMethod": "RPS",
                "SiteName": "user.auth.xboxlive.com",
                "RpsTicket": rps.as_str()
            }
        }),
    )?;
    let user_token = Secret::new(extract_xsts_token(&mut user)?);
    running(stop)?;

    let title_token = if !wam_rps_flow {
        match pop_device_token.as_ref() {
            Some(pop_dev) => match title_authenticate(c, &signer, pop_dev, &rps) {
                Ok(tt) => Some(tt),
                Err(e) => {
                    debug_log(&format!("stage=title-authenticate err={e}"));
                    None
                }
            },
            None => None,
        }
    } else {
        None
    };
    running(stop)?;

    let (xsts_device_token, xsts_contract) = match (&title_token, &pop_device_token) {
        (Some(_), Some(pop_dev)) => (pop_dev.as_str(), "1"),
        _ => (primary_device_token.as_str(), primary_contract),
    };
    let mut props = json!({
        "SandboxId": "RETAIL",
        "UserTokens": [user_token.as_str()],
        "DeviceToken": xsts_device_token
    });
    if let Some(ref tt) = title_token {
        props["TitleToken"] = V::String(tt.to_string());
    }
    let id_body = json!({
        "RelyingParty": XSTS_LIVE_RP,
        "TokenType": "JWT",
        "Properties": props.clone()
    });
    // Matches WamEventTokens.cs & NativeEventTokens.cs: unsigned xsts/authorize when Device+User only;
    // when TitleToken is present, sign with PoP key and fall back to unsigned if rejected.
    let mut id_resp = if title_token.is_some() {
        signed_post_json(c, &signer, XSTS, xsts_contract, &id_body)
            .or_else(|_| post_json_contract(c, XSTS, xsts_contract, &id_body))?
    } else {
        post_json_contract(c, XSTS, xsts_contract, &id_body)?
    };
    let (id_cred, id_xid) = parse_xbl_credential_from_auth(&mut id_resp, false)?;
    if !id_xid.is_empty() && id_xid != expected_xuid {
        return Err("Xbox account mismatch; existing token retained.".into());
    }
    let id_hdr = Secret::new(id_cred.header_value());
    let profile = Wire::get(c, &id_hdr, PROFILE_TAG, "2")?;
    drop(id_hdr);
    let users = profile["profileUsers"]
        .as_array()
        .ok_or("Xbox account mismatch; existing token retained.")?;
    if users.len() != 1 || number(&users[0]["id"]).as_deref() != Some(expected_xuid) {
        return Err("Xbox account mismatch; existing token retained.".into());
    }
    let source = if title_token.is_some() {
        "device+title-xsts"
    } else {
        "device-xsts"
    };
    if relying_party == XSTS_LIVE_RP {
        debug_log(&format!(
            "stage=device-bound-xsts source={source} contract={xsts_contract} sandbox=RETAIL rp=http://xboxlive.com"
        ));
        return Ok(SandboxAuth {
            cred: id_cred,
            xuid: expected_xuid.to_owned(),
            source,
            sandbox: "RETAIL".into(),
        });
    }
    running(stop)?;
    let ev_body = json!({
        "RelyingParty": relying_party,
        "TokenType": "JWT",
        "Properties": props
    });
    let mut ev_resp = if title_token.is_some() {
        signed_post_json(c, &signer, XSTS, xsts_contract, &ev_body)
            .or_else(|_| post_json_contract(c, XSTS, xsts_contract, &ev_body))?
    } else {
        post_json_contract(c, XSTS, xsts_contract, &ev_body)?
    };
    let (ev_cred, ev_xid) = parse_xbl_credential_from_auth(&mut ev_resp, require_expiry)?;
    if ev_cred.uhs != id_cred.uhs || (!ev_xid.is_empty() && ev_xid != expected_xuid) {
        return Err("Event account mismatch; existing token retained.".into());
    }
    debug_log(&format!(
        "stage=device-bound-xsts source={source} contract={xsts_contract} sandbox=RETAIL rp={relying_party}"
    ));
    Ok(SandboxAuth {
        cred: ev_cred,
        xuid: expected_xuid.to_owned(),
        source,
        sandbox: "RETAIL".into(),
    })
}

/// Acquires a `RETAIL`-authorized `http://xboxlive.com` credential for `s.uid`
/// so `achievements.xboxlive.com/.../update` has sandbox access (avoiding HTTP 412).
/// Priority matches the C# reference:
/// 1. Live `XBL3.0` authorization from running Xbox PC App (`XboxPcAppAuthorizationReader.cs`),
/// 2. WAM Xbox PC App `device-xsts` (`WamEventTokens.cs`),
/// 3. Saved login fallback (`NativeEventTokens.cs` / browser refresh).
/// When `exclude_auth` is provided, any token matching it is skipped so callers never reuse a failed token.
fn acquire_sandbox_unlock_auth(
    s: &Session,
    saved_login: Option<(&str, &str)>,
    exclude_auth: Option<&str>,
    stop: &Stop,
) -> R<SandboxAuth> {
    let c = client()?;
    let is_distinct = |auth: &SandboxAuth| {
        exclude_auth.is_none_or(|prev| auth.cred.header_value() != prev)
    };
    let mut errors: Vec<String> = Vec::new();
    match read_xbox_pc_app_auth(&c, &s.uid, exclude_auth, stop) {
        Ok(auth) if is_distinct(&auth) => return Ok(auth),
        Ok(auth) => {
            debug_log(&format!(
                "stage=sandbox-auth-acquire source={} skipped=duplicate-token",
                auth.source
            ));
            errors.push("xbox-pc-app:duplicate-token".into());
        }
        Err(e) => {
            debug_log(&format!("stage=sandbox-auth-acquire path=xbox-pc-app err={e}"));
            errors.push(format!("xbox-pc-app:{e}"));
        }
    }
    match wam::request_all_xbox_app(stop) {
        Ok(tickets) => {
            for ticket in tickets {
                match acquire_device_bound_xsts(
                    &c,
                    &ticket,
                    "t",
                    XBOX_APP_CLIENT_ID,
                    &s.uid,
                    XSTS_LIVE_RP,
                    stop,
                ) {
                    Ok(auth) if is_distinct(&auth) => return Ok(auth),
                    Ok(auth) => {
                        debug_log(&format!(
                            "stage=sandbox-auth-acquire source={} skipped=duplicate-token",
                            auth.source
                        ));
                        errors.push(format!("wam({}):duplicate-token", auth.source));
                    }
                    Err(e) => {
                        debug_log(&format!("stage=sandbox-auth-acquire path=wam err={e}"));
                        errors.push(format!("wam:{e}"));
                    }
                }
            }
        }
        Err(e) => {
            debug_log(&format!("stage=sandbox-auth-acquire path=wam-enum err={e}"));
            errors.push(format!("wam-enum:{e}"));
        }
    }
    if let Some((raw_app, saved_blob)) = saved_login {
        let app = if raw_app.trim().is_empty() {
            XBOX_APP_CLIENT_ID
        } else {
            raw_app
        };
        if !saved_blob.is_empty() {
            if let Ok(saved) = remember::open(saved_blob, app) {
                if saved.user == s.uid {
                    let saved_ticket = match &saved.method {
                        Method::Windows(account) => {
                            let prefix = if is_xbox_app_client(app) { "t" } else { "d" };
                            wam::request(app, wam::Mode::Silent(account), stop)
                                .map(|(access, _)| (access, prefix))
                        }
                        Method::Browser(refresh) => Wire::form(
                            &c,
                            TOKEN,
                            &[
                                ("client_id", app),
                                ("grant_type", "refresh_token"),
                                ("refresh_token", refresh),
                                ("scope", KEEP_SCOPE),
                            ],
                        )
                        .and_then(|mut m| take(&mut m, "access_token"))
                        .map(|access| (access, "d")),
                    };
                    match saved_ticket {
                        Ok((access, prefix)) => match acquire_device_bound_xsts(
                            &c,
                            &access,
                            prefix,
                            app,
                            &s.uid,
                            XSTS_LIVE_RP,
                            stop,
                        ) {
                            Ok(auth) if is_distinct(&auth) => return Ok(auth),
                            Ok(auth) => {
                                debug_log(&format!(
                                    "stage=sandbox-auth-acquire path=saved source={} skipped=duplicate-token",
                                    auth.source
                                ));
                                errors.push(format!("saved({}):duplicate-token", auth.source));
                            }
                            Err(e) => {
                                debug_log(&format!(
                                    "stage=sandbox-auth-acquire path=saved err={e}"
                                ));
                                errors.push(format!("saved:{e}"));
                            }
                        },
                        Err(e) => {
                            debug_log(&format!(
                                "stage=sandbox-auth-acquire path=saved-refresh err={e}"
                            ));
                            errors.push(format!("saved-refresh:{e}"));
                        }
                    }
                }
            }
        }
    }
    let detail = if errors.is_empty() {
        "no broker/saved token available".to_owned()
    } else {
        summarize_http_body(&errors.join(" | "))
    };
    Err(detail)
}

fn extract_xui_claim(v: &V) -> R<&V> {
    let claims = v
        .pointer("/DisplayClaims/xui")
        .ok_or("Ambiguous Xbox identity; existing token retained.")?;
    if claims.is_object() {
        return Ok(claims);
    }
    if let Some(arr) = claims.as_array() {
        if arr.len() == 1 {
            return Ok(&arr[0]);
        }
    }
    Err("Ambiguous Xbox identity; existing token retained.".into())
}

fn extract_xsts_token(v: &mut V) -> R<String> {
    let mut tok = take(v, "Token")
        .map_err(|_| "Invalid Xbox authorization response.".to_owned())?;
    let s = std::mem::take(&mut *tok);
    if s.is_empty() || s.len() > 131_072 || s.chars().any(char::is_whitespace) {
        return Err("Invalid Xbox authorization response.".into());
    }
    Ok(s)
}

/// Exchange the active session's Xbox user token for an `http://events.xboxlive.com` XBL3.0 credential.
/// Matches `NativeEventTokens.ExchangeAsync` / `WamEventTokens.ExchangeAsync` claim & expiry checks.
fn acquire_event_token_with(
    w: &impl Wire,
    s: &Session,
    stop: &Stop,
) -> R<Xbl3Credential> {
    running(stop)?;
    if s.expired() {
        return Err(EXPIRED.into());
    }
    if s.uid.parse::<u64>().is_err() || s.user_token.is_empty() {
        return Err("Sign in with Microsoft before retrieving an event token.".into());
    }
    let mut events = w.post(
        XSTS,
        json!({
            "Properties": {
                "SandboxId": "RETAIL",
                "UserTokens": [s.user_token.as_str()]
            },
            "RelyingParty": XSTS_EVENTS_RP,
            "TokenType": "JWT"
        }),
    )?;
    running(stop)?;
    let claim = extract_xui_claim(&events)?.clone();
    let uhs = claim["uhs"].as_str().unwrap_or_default();
    let xid = claim["xid"].as_str().unwrap_or_default();
    if uhs.is_empty()
        || uhs != s.cred.uhs
        || (!xid.is_empty() && xid != s.uid)
    {
        return Err("Event account mismatch; existing token retained.".into());
    }
    let not_after = events["NotAfter"]
        .as_str()
        .and_then(parse_rfc3339_utc)
        .filter(|&exp| exp > SystemTime::now() + Duration::from_secs(60))
        .ok_or("Event-token expiry is missing or too soon; existing token retained.")?;
    let token = extract_xsts_token(&mut events)?;
    Ok(Xbl3Credential {
        uhs: uhs.to_owned(),
        not_after,
        token,
    })
}

/// Full RPS user + identity profile verification + events XSTS exchange (matching `NativeEventTokens.cs` / `WamEventTokens.cs`).
fn acquire_event_token_from_msa(
    w: &impl Wire,
    access: Secret<String>,
    rps_prefix: &str,
    expected_xuid: &str,
    stop: &Stop,
) -> R<Xbl3Credential> {
    running(stop)?;
    if expected_xuid.parse::<u64>().is_err() || access.trim().is_empty() {
        return Err("Sign in with Microsoft before retrieving an event token.".into());
    }
    let rps = if rps_prefix == "t" && access.starts_with("t=") {
        Secret::new(access.to_string())
    } else {
        Secret::new(format!("{rps_prefix}={}", &*access))
    };
    let mut user = w.post(
        XUSER,
        json!({
            "RelyingParty": "http://auth.xboxlive.com",
            "TokenType": "JWT",
            "Properties": {
                "AuthMethod": "RPS",
                "SiteName": "user.auth.xboxlive.com",
                "RpsTicket": rps.as_str()
            }
        }),
    )?;
    drop(rps);
    drop(access);
    let user_token = Secret::new(extract_xsts_token(&mut user)?);
    running(stop)?;
    let mut identity = w.post(
        XSTS,
        json!({
            "RelyingParty": XSTS_LIVE_RP,
            "TokenType": "JWT",
            "Properties": {
                "SandboxId": "RETAIL",
                "UserTokens": [user_token.as_str()]
            }
        }),
    )?;
    let id_claim = extract_xui_claim(&identity)?.clone();
    let hash = id_claim["uhs"].as_str().unwrap_or_default().to_owned();
    let xid = id_claim["xid"].as_str().unwrap_or_default();
    if hash.is_empty()
        || hash.chars().any(char::is_whitespace)
        || hash.contains(';')
        || (!xid.is_empty() && xid != expected_xuid)
    {
        return Err("Xbox account mismatch; existing token retained.".into());
    }
    let id_token = Secret::new(extract_xsts_token(&mut identity)?);
    let auth_header = Secret::new(format!("XBL3.0 x={hash};{}", &*id_token));
    running(stop)?;
    let profile = w.get(&auth_header, PROFILE_TAG, "2")?;
    drop(auth_header);
    drop(id_token);
    let users = profile["profileUsers"]
        .as_array()
        .ok_or("Xbox account mismatch; existing token retained.")?;
    if users.len() != 1 || number(&users[0]["id"]).as_deref() != Some(expected_xuid) {
        return Err("Xbox account mismatch; existing token retained.".into());
    }
    running(stop)?;
    let mut events = w.post(
        XSTS,
        json!({
            "RelyingParty": XSTS_EVENTS_RP,
            "TokenType": "JWT",
            "Properties": {
                "SandboxId": "RETAIL",
                "UserTokens": [user_token.as_str()]
            }
        }),
    )?;
    let event_claim = extract_xui_claim(&events)?.clone();
    let event_uhs = event_claim["uhs"].as_str().unwrap_or_default();
    let event_xid = event_claim["xid"].as_str().unwrap_or_default();
    if event_uhs != hash || (!event_xid.is_empty() && event_xid != expected_xuid) {
        return Err("Event account mismatch; existing token retained.".into());
    }
    let not_after = events["NotAfter"]
        .as_str()
        .and_then(parse_rfc3339_utc)
        .filter(|&exp| exp > SystemTime::now() + Duration::from_secs(60))
        .ok_or("Event-token expiry is missing or too soon; existing token retained.")?;
    let event_token = extract_xsts_token(&mut events)?;
    Ok(Xbl3Credential {
        uhs: hash,
        not_after,
        token: event_token,
    })
}

/// Retrieve an event token using WAM device-bound exchange (`WamEventTokens.cs` / `NativeEventTokens.cs`),
/// falling back to the active session user token or saved Windows sign-in.
pub fn acquire_event_token(
    s: &Session,
    saved_login: Option<(&str, &str)>,
    stop: &Stop,
) -> R<Xbl3Credential> {
    let c = client()?;
    let mut wam_errors: Vec<String> = Vec::new();
    match wam::request_all_xbox_app(stop) {
        Ok(tickets) => {
            for ticket in tickets {
                match acquire_device_bound_xsts(
                    &c,
                    &ticket,
                    "t",
                    XBOX_APP_CLIENT_ID,
                    &s.uid,
                    XSTS_EVENTS_RP,
                    stop,
                ) {
                    Ok(auth) => return Ok(auth.cred),
                    Err(e) => wam_errors.push(e),
                }
            }
        }
        Err(e) => wam_errors.push(e),
    }
    match acquire_event_token_with(&c, s, stop) {
        Ok(cred) => Ok(cred),
        Err(first_err) => {
            let mut saved_errors: Vec<String> = Vec::new();
            if let Some((app, saved_blob)) = saved_login {
                if !saved_blob.is_empty() {
                    match remember::open(saved_blob, app) {
                        Ok(saved) if saved.user == s.uid => {
                            if let Method::Windows(ref account) = saved.method {
                                match wam::request(app, wam::Mode::Silent(account), stop) {
                                    Ok((access, _)) => {
                                        let prefix = if is_xbox_app_client(app) {
                                            "t"
                                        } else {
                                            "d"
                                        };
                                        match acquire_device_bound_xsts(
                                            &c,
                                            &access,
                                            prefix,
                                            app,
                                            &s.uid,
                                            XSTS_EVENTS_RP,
                                            stop,
                                        ) {
                                            Ok(auth) => return Ok(auth.cred),
                                            Err(device_err) => {
                                                match acquire_event_token_from_msa(
                                                    &c,
                                                    access,
                                                    prefix,
                                                    &s.uid,
                                                    stop,
                                                ) {
                                                    Ok(cred) => return Ok(cred),
                                                    Err(msa_err) => {
                                                        saved_errors.push(format!(
                                                            "device-bound: {device_err}; msa: {msa_err}"
                                                        ))
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    Err(e) => saved_errors.push(e),
                                }
                            }
                        }
                        Ok(_) => {}
                        Err(e) => saved_errors.push(e),
                    }
                }
            }
            let mut parts = vec![first_err];
            if !wam_errors.is_empty() {
                parts.push(format!("wam: {}", wam_errors.join("; ")));
            }
            if !saved_errors.is_empty() {
                parts.push(format!("saved: {}", saved_errors.join("; ")));
            }
            Err(parts.join("; "))
        }
    }
}
fn pages_v(
    w: &impl Wire,
    s: &Session,
    path: &str,
    which: &str,
    title: Option<u32>,
    version: &str,
    max_items: &str,
    stop: &Stop,
) -> R<Vec<V>> {
    let host = if path == "progress/titleachievements" {
        "progress.xboxlive.com"
    } else {
        "achievements.xboxlive.com"
    };
    let mut url = url::Url::parse(&format!(
        "https://{host}/users/xuid({})/{path}",
        s.uid
    ))
    .unwrap();
    url.query_pairs_mut().append_pair("maxItems", max_items);
    if let Some(id) = title {
        url.query_pairs_mut()
            .append_pair("titleId", &id.to_string());
    }
    let mut cont = String::new();
    let mut seen = HashSet::new();
    let mut rows = vec![];
    let mut bytes = 0;
    for _ in 0..100 {
        running(stop)?;
        if s.expired() {
            return Err(EXPIRED.into());
        }
        let mut current = url.clone();
        if !cont.is_empty() {
            current
                .query_pairs_mut()
                .append_pair("continuationToken", &cont);
            thread::sleep(Duration::from_millis(200));
            running(stop)?;
        }
        let mut v = w.get(&s.auth_header(), current.as_str(), version).map_err(|e| {
            if !cont.is_empty() && e.starts_with("Xbox read (404)") {
                "A later page was unavailable. The partial result was discarded.".to_string()
            } else {e}
        })?;
        running(stop)?;
        bytes += v.to_string().len();
        if bytes > 32 * 1024 * 1024 {
            return Err("This collection exceeds the session size limit.".into());
        }
        let V::Array(mut a) = v.get_mut(which).ok_or(BAD)?.take() else {
            return Err(BAD.into());
        };
        let page_count = a.len();
        rows.append(&mut a);
        debug_log(&format!(
            "path={path} key={which} contract={version} page_items={page_count} total_items={}",
            rows.len()
        ));
        if rows.len() > 20000 {
            return Err("Too many results. No partial data saved.".into());
        }
        cont = v["pagingInfo"]["continuationToken"]
            .as_str()
            .unwrap_or_default()
            .into();
        if cont.is_empty() {
            return Ok(rows);
        }
        if cont.len() > 4096 || !seen.insert(cont.clone()) {
            return Err("Xbox returned an invalid page marker. Try again later.".into());
        }
    }
    Err("Paging limit reached. Partial data was discarded.".into())
}
#[cfg(test)]
fn pages(
    w: &impl Wire,
    s: &Session,
    path: &str,
    which: &str,
    title: Option<u32>,
    stop: &Stop,
) -> R<Vec<V>> {
    pages_v(w, s, path, which, title, "2", "200", stop)
}
pub struct History {
    pub progress_only: bool,
    pub titles: Vec<Game>,
    pub configs: HashMap<String, String>,
    pub account_mythics: Option<u32>,
}
fn convert_history(rows: Vec<V>) -> R<History> {
    convert_history_with_summary(rows, None)
}
fn convert_history_with_summary(rows: Vec<V>, account_mythics: Option<u32>) -> R<History> {
    let mut ids = HashMap::<String, usize>::new();
    let mut titles: Vec<Game> = vec![];
    let mut configs = HashMap::new();
    for r in rows {
        let Some(id) = num(&r["titleId"])
            .filter(|n| *n != 0)
            .map(|n| n.to_string())
        else {
            return Err(BAD.into());
        };
        let counts = crate::progress::counts(&r);
        if let Some(&i) = ids.get(&id) {
            crate::progress::improve(&mut titles[i], counts);
            let config = name(&r["serviceConfigId"]);
            if guid(&config) {
                configs.entry(id).or_insert(config);
            }
            continue;
        }
        ids.insert(id.clone(), titles.len());
        let raw_title = name(&r["name"]);
        let title = if raw_title.is_empty() {
            if r["achievement"].is_object() {
                id.clone()
            } else {
                return Err(BAD.into());
            }
        } else {
            raw_title
        };
        let devices = if let Some(arr) = r["devices"].as_array() {
            arr.iter()
                .map(name)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        } else {
            let dev = name(&r["platform"]);
            if dev.is_empty() {
                vec![]
            } else {
                vec![dev]
            }
        };
        let mythic = crate::progress::summary(&r).and_then(|a| {
            a["isMythic"].as_bool().or_else(|| {
                let bc = num(&a["baseGameCount"])?;
                let bd = num(&a["baseGameCompleted"])?;
                (bc > 0).then_some(bd >= bc)
            })
        });
        let last_played = r
            .pointer("/titleHistory/lastTimePlayed")
            .and_then(V::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let image = r["displayImage"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned);
        let config = name(&r["serviceConfigId"]);
        if guid(&config) {
            configs.insert(id.clone(), config);
        }
        let package=["pfn","packageFamilyName"].iter().find_map(|k|
            r[*k].as_str().filter(|s|!s.is_empty() && s.len()<=255).map(str::to_owned));
        let kind=r["type"].as_str().filter(|s|!s.is_empty() && s.len()<=80).map(str::to_owned);
        titles.push(Game {
            package,kind,
            id,
            name: title,
            completed: counts.earned.unwrap_or_default(),
            total: counts.total,
            score: counts.score,
            progress_known: counts.earned.is_some(),
            mythic,
            image,
            last_played,
            devices,
            ..Default::default()
        });
    }
    enrich(&mut titles);
    Ok(History {
        progress_only:false,
        titles,
        configs,
        account_mythics,
    })
}
pub struct Presence {
    pub description: String,
    pub current: Option<String>,
}
fn parse_presence(v: V, expected: &str) -> R<Presence> {
    if number(&v["xuid"]).as_deref() != Some(expected) {
        return Err("Xbox presence did not match the signed-in profile.".into());
    }
    let state = name(&v["state"]);
    if state.is_empty() {
        return Err("Xbox did not return a presence state.".into());
    }
    let mut titles = vec![];
    if !state.eq_ignore_ascii_case("offline") {
        for dev in v["devices"].as_array().into_iter().flatten() {
            for t in dev["titles"].as_array().into_iter().flatten() {
                let Some(id) = num(&t["id"]).filter(|n| *n > 0) else {
                    continue;
                };
                let title = name(&t["name"]);
                if name(&t["state"]).eq_ignore_ascii_case("active") && !title.is_empty() {
                    let rank = match name(&t["placement"]).to_ascii_lowercase().as_str() {
                        "full" | "fill" | "fullscreen" => 0,
                        "background" => 2,
                        _ => 1,
                    };
                    titles.push((rank, id, title, name(&dev["type"])));
                }
            }
        }
    }
    titles.sort_by_key(|row| row.0);
    if let Some((_, id, title, device)) = titles.first() {
        Ok(Presence {
            description: format!("{state}   ·   {title}   ·   {device}"),
            current: Some(id.to_string()),
        })
    } else {
        Ok(Presence {
            description: format!("{state}   ·   No active game reported"),
            current: None,
        })
    }
}
pub fn presence(s: &Session, stop: &Stop) -> R<Presence> {
    running(stop)?;
    if s.expired() {
        return Err(EXPIRED.into());
    }
    let v = Wire::get(
        &client()?,
        &s.auth_header(),
        "https://userpresence.xboxlive.com/users/me?level=title",
        "3",
    )?;
    running(stop)?;
    parse_presence(v, &s.uid)
}

/// Pure request-shape helper matching `SpoofRequest.SanitizeXauth`.
pub fn sanitize_xauth(value: &str) -> String {
    let text = value.trim();
    const PREFIX: &str = "XBL3.0 x=";
    let Some(start) = text.find(PREFIX) else {
        return String::new();
    };
    let bytes = text.as_bytes();
    let mut i = start + PREFIX.len();
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == start + PREFIX.len() || i >= bytes.len() || bytes[i] != b';' {
        return String::new();
    }
    let mut end = i + 1;
    while end < bytes.len() {
        let ch = text[end..].chars().next().unwrap_or('\0');
        if ch <= ' ' || ch.is_control() {
            break;
        }
        end += ch.len_utf8();
    }
    text[start..end].to_owned()
}

/// The four presence heartbeat URIs in exact C# `SpoofRequest.HeartbeatUris` order.
pub fn heartbeat_uris(xuid: &str) -> [String; 4] {
    [
        format!("https://userpresence.xboxlive.com/users/xuid({xuid})/devices/current"),
        "https://userpresence.xboxlive.com/users/me/devices/current".to_owned(),
        format!("https://presence-heartbeat.xboxlive.com/users/xuid({xuid})/devices/current/"),
        "https://presence-heartbeat.xboxlive.com/users/me/devices/current/".to_owned(),
    ]
}

/// Optional paired PC presence authorization held in memory (matches `DesktopModel.PcPresence.cs`).
pub struct PcPresenceAuthorization {
    pub xuid: String,
    pub authorization: Secret<String>,
    pub expires_at: Option<SystemTime>,
}

impl PcPresenceAuthorization {
    pub fn is_valid_for(&self, xuid: &str) -> bool {
        self.xuid == xuid
            && !sanitize_xauth(&self.authorization).is_empty()
            && self
                .expires_at
                .is_none_or(|exp| exp > SystemTime::now() + Duration::from_secs(60))
    }
}

pub struct SpoofResult {
    pub title_id: String,
    pub title_name: String,
    pub endpoint: String,
    pub status_code: u16,
    pub auth_source: &'static str,
    pub active: bool,
    pub event_token: Option<Xbl3Credential>,
    pub used_auth: Option<Secret<String>>,
}

impl std::fmt::Debug for SpoofResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpoofResult")
            .field("title_id", &self.title_id)
            .field("title_name", &self.title_name)
            .field("endpoint", &self.endpoint)
            .field("status_code", &self.status_code)
            .field("auth_source", &self.auth_source)
            .field("active", &self.active)
            .field("event_token", &self.event_token)
            .field("used_auth", &self.used_auth.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

pub(crate) trait PresenceWire {
    fn post_presence(&self, auth: &str, url: &str, body: V) -> R<u16>;
    fn delete_presence(&self, auth: &str, url: &str) -> R<u16>;
}

impl PresenceWire for Client {
    fn post_presence(&self, auth: &str, url: &str, body: V) -> R<u16> {
        let mut hv = HeaderValue::from_str(auth).map_err(|_| BAD)?;
        hv.set_sensitive(true);
        let body_str = serde_json::to_string(&body).map_err(|_| BAD)?;
        let res = Client::post(self, url)
            .header(AUTHORIZATION, hv)
            .header("Accept-Language", locale())
            .header("Accept", "application/json")
            .header("x-xbl-contract-version", "3")
            .header("Content-Type", "application/json; charset=utf-8")
            .body(body_str)
            .send()
            .map_err(|_| format!("Presence spoofing. {NETWORK}"))?;
        let status = res.status().as_u16();
        let snippet = if !(200..300).contains(&status) {
            summarize_http_body(&res.text().unwrap_or_default())
        } else {
            String::new()
        };
        debug_log(&format!(
            "stage=presence-spoof endpoint={url} status={status} body={snippet}"
        ));
        Ok(status)
    }

    fn delete_presence(&self, auth: &str, url: &str) -> R<u16> {
        let mut hv = HeaderValue::from_str(auth).map_err(|_| BAD)?;
        hv.set_sensitive(true);
        let res = Client::delete(self, url)
            .header(AUTHORIZATION, hv)
            .header("Accept-Language", locale())
            .header("Accept", "application/json")
            .header("x-xbl-contract-version", "3")
            .send()
            .map_err(|_| format!("Stop presence spoofing. {NETWORK}"))?;
        let status = res.status().as_u16();
        debug_log(&format!("stage=presence-stop endpoint={url} status={status}"));
        Ok(status)
    }
}

fn is_retryable_presence_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500..=599)
}

fn sleep_with_stop(duration: Duration, stop: &Stop) -> R<()> {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        running(stop)?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        thread::sleep(remaining.min(Duration::from_millis(100)));
    }
    running(stop)
}

pub(crate) fn heartbeat_request_body(title_id: u32) -> V {
    // Matches C# `HeartbeatRequest` / `TitleRequest` in `XboxApiRequest.cs`.
    json!({
        "titles": [
            {
                "expiration": 600,
                "id": title_id.to_string(),
                "state": "active",
                "sandbox": "RETAIL"
            }
        ]
    })
}

#[derive(Debug)]
enum PresenceSendErr {
    Unauthorized,
    Forbidden,
    Retryable(u16, Option<String>),
    Other(String),
}

fn send_presence_heartbeat_once(
    w: &impl PresenceWire,
    xuid: &str,
    title_id: u32,
    title_name: &str,
    clean_auth: &str,
    auth_source: &'static str,
    stop: &Stop,
) -> Result<SpoofResult, PresenceSendErr> {
    let body = heartbeat_request_body(title_id);
    let mut last_status = 0u16;
    let mut last_err: Option<String> = None;
    for uri in heartbeat_uris(xuid) {
        if let Err(e) = running(stop) {
            return Err(PresenceSendErr::Other(e));
        }
        match w.post_presence(clean_auth, &uri, body.clone()) {
            Ok(code) if (200..300).contains(&code) => {
                return Ok(SpoofResult {
                    title_id: title_id.to_string(),
                    title_name: title_name.to_owned(),
                    endpoint: uri,
                    status_code: code,
                    auth_source,
                    active: true,
                    event_token: None,
                    used_auth: Some(Secret::new(clean_auth.to_owned())),
                });
            }
            Ok(401) => return Err(PresenceSendErr::Unauthorized),
            Ok(code) => {
                last_status = code;
            }
            Err(e) => {
                last_err = Some(e);
            }
        }
    }
    if is_retryable_presence_status(last_status)
        || (last_status == 0 && last_err.as_deref().is_some_and(|e| e.contains(NETWORK)))
    {
        return Err(PresenceSendErr::Retryable(last_status, last_err));
    }
    if last_status == 403 {
        return Err(PresenceSendErr::Forbidden);
    }
    if let Some(err) = last_err {
        return Err(PresenceSendErr::Other(err));
    }
    Err(PresenceSendErr::Other(format!(
        "Presence spoofing refused (HTTP {last_status}). Check your Xbox sign-in or account permissions."
    )))
}

fn send_presence_with_recovery(
    w: &impl PresenceWire,
    xuid: &str,
    title_id: u32,
    title_name: &str,
    clean_auth: &str,
    auth_source: &'static str,
    stop: &Stop,
    mut wait: impl FnMut(Duration, &Stop) -> R<()>,
) -> Result<SpoofResult, PresenceSendErr> {
    // Matches C# `PresenceRecovery.cs`: bounded retry [5s, 15s, 30s] on retryable status/network errors.
    const BACKOFF_SECS: [u64; 3] = [5, 15, 30];
    let mut attempt = 0usize;
    loop {
        match send_presence_heartbeat_once(
            w,
            xuid,
            title_id,
            title_name,
            clean_auth,
            auth_source,
            stop,
        ) {
            Ok(res) => return Ok(res),
            Err(PresenceSendErr::Retryable(code, msg)) if attempt < BACKOFF_SECS.len() => {
                let delay = Duration::from_secs(BACKOFF_SECS[attempt]);
                attempt += 1;
                debug_log(&format!(
                    "stage=presence-retry attempt={attempt}/{} wait={}s status={code} err={}",
                    BACKOFF_SECS.len(),
                    delay.as_secs(),
                    msg.as_deref().unwrap_or("-")
                ));
                if let Err(e) = wait(delay, stop) {
                    return Err(PresenceSendErr::Other(e));
                }
            }
            Err(e) => return Err(e),
        }
    }
}

pub(crate) fn send_presence_heartbeat_with(
    w: &impl PresenceWire,
    s: &Session,
    title_id: u32,
    title_name: &str,
    override_auth: Option<&str>,
    stop: &Stop,
) -> R<SpoofResult> {
    running(stop)?;
    if s.expired() {
        return Err(EXPIRED.into());
    }
    if title_id == 0 {
        return Err("Invalid Title ID.".into());
    }
    let (raw_auth, auth_source) = match override_auth {
        Some(a) => (Secret::new(a.to_owned()), "pc-paired"),
        None => (s.auth_header(), "session-user-only"),
    };
    let clean_auth = Secret::new(sanitize_xauth(&raw_auth));
    if clean_auth.is_empty() {
        return Err("Xbox authorization header could not be sanitized for presence spoofing.".into());
    }
    match send_presence_with_recovery(
        w,
        &s.uid,
        title_id,
        title_name,
        &clean_auth,
        auth_source,
        stop,
        |_, st| running(st),
    ) {
        Ok(res) => Ok(res),
        Err(PresenceSendErr::Unauthorized) => Err(EXPIRED.into()),
        Err(PresenceSendErr::Forbidden) => Err(
            "Xbox refused presence heartbeat (HTTP 403). Open and sign in to the Xbox PC app with the same account, then retry spoofing."
                .into(),
        ),
        Err(PresenceSendErr::Retryable(code, msg)) => Err(msg.unwrap_or_else(|| {
            format!("Presence spoofing failed after retries (HTTP {code}).")
        })),
        Err(PresenceSendErr::Other(e)) => Err(e),
    }
}

pub(crate) fn stop_presence_spoof_with(
    w: &impl PresenceWire,
    s: &Session,
    override_auth: Option<&str>,
    stop: &Stop,
) -> R<()> {
    running(stop)?;
    if s.expired() {
        return Err(EXPIRED.into());
    }
    let raw_auth = match override_auth {
        Some(a) => Secret::new(a.to_owned()),
        None => s.auth_header(),
    };
    let clean_auth = Secret::new(sanitize_xauth(&raw_auth));
    if clean_auth.is_empty() {
        return Err("Xbox authorization header could not be sanitized.".into());
    }
    let mut saw_not_found = false;
    let mut last_status = 0u16;
    let mut last_err: Option<String> = None;
    for uri in heartbeat_uris(&s.uid) {
        running(stop)?;
        match w.delete_presence(&clean_auth, &uri) {
            Ok(code) if (200..300).contains(&code) => return Ok(()),
            // 404 on a variant that was never set is normal; keep clearing the rest (XboxApiClient.cs).
            Ok(404) => {
                saw_not_found = true;
            }
            Ok(401) => return Err(EXPIRED.into()),
            Ok(code) => last_status = code,
            Err(e) => last_err = Some(e),
        }
    }
    if saw_not_found && last_status == 0 && last_err.is_none() {
        return Ok(());
    }
    if let Some(err) = last_err {
        return Err(err);
    }
    if saw_not_found {
        return Ok(());
    }
    Err(format!("Could not stop presence spoofing (HTTP {last_status})."))
}

fn push_unique_presence_candidate(
    candidates: &mut Vec<(Secret<String>, &'static str)>,
    raw: String,
    source: &'static str,
) {
    let clean = sanitize_xauth(&raw);
    if clean.is_empty() {
        return;
    }
    if !candidates.iter().any(|(existing, _)| existing.as_str() == clean) {
        candidates.push((Secret::new(clean), source));
    }
}

/// Resolves presence authorization on Windows in exact C# priority order:
/// 1. Explicit PC-paired override (if provided),
/// 2. Live profile-validated Xbox PC App token (`XboxPcAppAuthorizationReader`),
/// 3. Device-bound `RETAIL` XSTS via WAM / saved login (`acquire_sandbox_unlock_auth`),
/// 4. Session `XBL3.0` header fallback.
fn resolve_presence_auth_candidates(
    c: &Client,
    s: &Session,
    override_auth: Option<&str>,
    saved_login: Option<(&str, &str)>,
    stop: &Stop,
) -> Vec<(Secret<String>, &'static str)> {
    let mut candidates: Vec<(Secret<String>, &'static str)> = Vec::new();
    if let Some(a) = override_auth {
        push_unique_presence_candidate(&mut candidates, a.to_owned(), "pc-paired");
    }
    // Always check fresh Xbox PC App auth (matches C# DesktopModel.Stats.cs Windows loop).
    match read_xbox_pc_app_auth(c, &s.uid, None, stop) {
        Ok(auth) => {
            debug_log(&format!(
                "stage=presence-auth-resolve source={} ok=true",
                auth.source
            ));
            push_unique_presence_candidate(
                &mut candidates,
                auth.cred.header_value(),
                auth.source,
            );
        }
        Err(e) => {
            debug_log(&format!("stage=presence-auth-resolve path=xbox-pc-app err={e}"));
        }
    }
    // If Xbox PC App didn't yield a live token, try WAM / saved-login Device-bound RETAIL XSTS.
    if candidates.is_empty() {
        match acquire_sandbox_unlock_auth(s, saved_login, None, stop) {
            Ok(auth) => {
                debug_log(&format!(
                    "stage=presence-auth-resolve source={} ok=true",
                    auth.source
                ));
                push_unique_presence_candidate(
                    &mut candidates,
                    auth.cred.header_value(),
                    auth.source,
                );
            }
            Err(e) => {
                debug_log(&format!("stage=presence-auth-resolve path=sandbox-auth err={e}"));
            }
        }
    }
    push_unique_presence_candidate(
        &mut candidates,
        s.auth_header().to_string(),
        "session-user-only",
    );
    candidates
}

pub fn spoof_presence(
    s: &Session,
    title_id: u32,
    title_name: &str,
    override_auth: Option<&str>,
    warm_event_token: bool,
    saved_login: Option<(&str, &str)>,
    stop: &Stop,
) -> R<SpoofResult> {
    running(stop)?;
    if s.expired() {
        return Err(EXPIRED.into());
    }
    if title_id == 0 {
        return Err("Invalid Title ID.".into());
    }
    let c = client()?;
    let mut candidates = resolve_presence_auth_candidates(&c, s, override_auth, saved_login, stop);
    let mut tried_sandbox_fallback = candidates
        .iter()
        .any(|(_, src)| matches!(*src, "device-xsts" | "device+title-xsts" | "sisu"));
    let mut last_forbidden = false;
    let mut last_err: Option<String> = None;
    let mut idx = 0usize;
    while idx < candidates.len() {
        let (clean_auth, auth_source) = &candidates[idx];
        let auth_source = *auth_source;
        let auth_str = clean_auth.as_str().to_owned();
        idx += 1;
        match send_presence_with_recovery(
            &c,
            &s.uid,
            title_id,
            title_name,
            &auth_str,
            auth_source,
            stop,
            sleep_with_stop,
        ) {
            Ok(mut result) => {
                debug_log(&format!(
                    "stage=presence-spoof-ok title={title_id} source={auth_source} status={} endpoint={}",
                    result.status_code, result.endpoint
                ));
                if warm_event_token {
                    if let Ok(tok) = acquire_event_token(s, saved_login, stop) {
                        result.event_token = Some(tok);
                    }
                }
                return Ok(result);
            }
            Err(PresenceSendErr::Forbidden) => {
                debug_log(&format!(
                    "stage=presence-spoof-403 title={title_id} source={auth_source}"
                ));
                last_forbidden = true;
                if !tried_sandbox_fallback {
                    tried_sandbox_fallback = true;
                    if let Ok(auth) =
                        acquire_sandbox_unlock_auth(s, saved_login, Some(&auth_str), stop)
                    {
                        let clean = sanitize_xauth(&auth.cred.header_value());
                        if !clean.is_empty()
                            && !candidates.iter().any(|(existing, _)| existing.as_str() == clean)
                        {
                            candidates.push((Secret::new(clean), auth.source));
                        }
                    }
                }
            }
            Err(PresenceSendErr::Unauthorized) => {
                debug_log(&format!(
                    "stage=presence-spoof-401 title={title_id} source={auth_source}"
                ));
                // If an override or Xbox PC App token was stale, try remaining candidates before failing with EXPIRED.
                if idx >= candidates.len() {
                    return Err(EXPIRED.into());
                }
                last_err = Some(EXPIRED.into());
            }
            Err(PresenceSendErr::Retryable(code, msg)) => {
                return Err(msg.unwrap_or_else(|| {
                    format!("Presence spoofing failed after retries (HTTP {code}).")
                }));
            }
            Err(PresenceSendErr::Other(e)) => {
                last_err = Some(e);
            }
        }
    }
    if last_forbidden {
        return Err(
            "Xbox refused presence heartbeat (HTTP 403). Open and sign in to the Xbox PC app with the same account, then retry spoofing."
                .into(),
        );
    }
    Err(last_err.unwrap_or_else(|| {
        "Presence spoofing failed. Check your Xbox sign-in or open the Xbox PC app.".into()
    }))
}

pub fn stop_presence_spoof(
    s: &Session,
    override_auth: Option<&str>,
    saved_login: Option<(&str, &str)>,
    stop: &Stop,
) -> R<()> {
    running(stop)?;
    if s.expired() {
        return Err(EXPIRED.into());
    }
    let c = client()?;
    let candidates = resolve_presence_auth_candidates(&c, s, override_auth, saved_login, stop);
    let mut last_err: Option<String> = None;
    for (clean_auth, _) in candidates {
        match stop_presence_spoof_with(&c, s, Some(&clean_auth), stop) {
            Ok(()) => return Ok(()),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| "Could not stop presence spoofing.".into()))
}

/// A single unlocked achievement entry from an Exophase or Xbox Live reference profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReferenceUnlock {
    pub id: String,
    pub name: String,
    pub timestamp: u64,
}

#[derive(Clone, Debug)]
pub struct ReferenceQueueResult {
    pub title_id: String,
    pub gamertag: String,
    pub source: String,
    pub unlocks: Vec<ReferenceUnlock>,
}

fn norm_match_text(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

pub fn parse_exophase_player_id(html: &str) -> Option<String> {
    for needle in [
        "\"playerProfileId\":",
        "playerProfileId\":",
        "playerProfileId =",
        "playerProfileId=",
        "data-playerid=\"",
        "/public/player/",
    ] {
        if let Some(idx) = html.find(needle) {
            let rest = &html[idx + needle.len()..];
            let digits: String = rest
                .chars()
                .skip_while(|c| c.is_whitespace() || *c == '"' || *c == '\'' || *c == ':')
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if !digits.is_empty() && digits.parse::<u64>().unwrap_or(0) > 0 {
                return Some(digits);
            }
        }
    }
    None
}

pub fn parse_exophase_games(json_text: &str) -> Vec<(String, String, String)> {
    let Ok(doc) = serde_json::from_str::<V>(json_text.trim_start_matches('\u{feff}')) else {
        return vec![];
    };
    let Some(list) = doc.get("games").and_then(V::as_array) else {
        return vec![];
    };
    let mut out = Vec::with_capacity(list.len());
    for g in list {
        let master = g
            .get("master_id")
            .or_else(|| g.get("id"))
            .and_then(|v| v.as_u64().map(|n| n.to_string()).or_else(|| v.as_str().map(str::to_owned)))
            .unwrap_or_default();
        let meta = g.get("meta").unwrap_or(g);
        let title = meta
            .get("title")
            .or_else(|| g.get("title"))
            .and_then(V::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        let endpoint = meta
            .get("endpoint_awards")
            .or_else(|| g.get("endpoint_awards"))
            .and_then(V::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if !master.is_empty() && !title.is_empty() {
            out.push((master, title, endpoint));
        }
    }
    out
}

pub fn parse_exophase_earned(json_text: &str) -> Vec<ReferenceUnlock> {
    let Ok(doc) = serde_json::from_str::<V>(json_text.trim_start_matches('\u{feff}')) else {
        return vec![];
    };
    let Some(list) = doc
        .get("list")
        .or_else(|| doc.get("awards"))
        .and_then(V::as_array)
    else {
        return vec![];
    };
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        let name = item
            .get("name")
            .or_else(|| item.get("title"))
            .and_then(V::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if name.is_empty() {
            continue;
        }
        let ts = item
            .get("timestamp")
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
            })
            .unwrap_or(0);
        let id = item
            .get("id")
            .or_else(|| item.get("award_id"))
            .and_then(|v| v.as_u64().map(|n| n.to_string()).or_else(|| v.as_str().map(str::to_owned)))
            .unwrap_or_default();
        out.push(ReferenceUnlock {
            id,
            name,
            timestamp: ts,
        });
    }
    out.sort_by_key(|u| (u.timestamp == 0, u.timestamp));
    out
}

fn exophase_client() -> R<Client> {
    Client::builder()
        .timeout(Duration::from_secs(20))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AchievementLabs/1.0")
        .build()
        .map_err(|_| "Could not initialize HTTP client for Exophase.".into())
}

fn fetch_exophase_unlocks(
    gamertag: &str,
    title_name: &str,
    stop: &Stop,
) -> R<Vec<ReferenceUnlock>> {
    running(stop)?;
    let http = exophase_client()?;
    let encoded_gt: String = url::form_urlencoded::byte_serialize(gamertag.trim().as_bytes()).collect();
    let profile_url = format!("https://www.exophase.com/xbox/user/{encoded_gt}/");
    let resp = http
        .get(&profile_url)
        .send()
        .map_err(|_| format!("Could not reach exophase.com for {gamertag}."))?;
    if !resp.status().is_success() {
        return Err(format!(
            "Exophase profile for '{gamertag}' returned HTTP {}.",
            resp.status().as_u16()
        ));
    }
    let html = resp
        .text()
        .map_err(|_| "Could not read Exophase profile page.")?;
    let player_id = parse_exophase_player_id(&html).ok_or_else(|| {
        format!("Could not find public Exophase player ID for '{gamertag}'.")
    })?;
    let want_norm = norm_match_text(title_name);
    if want_norm.is_empty() {
        return Err("Select a game with a title name first.".into());
    }
    let mut best: Option<(usize, String, String)> = None;
    for page in 1..=25 {
        running(stop)?;
        let games_url = format!(
            "https://api.exophase.com/public/player/{player_id}/games?page={page}&environment=&sort=1&showHidden=0"
        );
        let r = http
            .get(&games_url)
            .header("Accept", "application/json")
            .send()
            .map_err(|_| "Could not read games list from Exophase.")?;
        if !r.status().is_success() {
            break;
        }
        let body = r.text().unwrap_or_default();
        let games = parse_exophase_games(&body);
        if games.is_empty() {
            break;
        }
        for (master_id, name, endpoint) in &games {
            let gn = norm_match_text(name);
            if gn == want_norm {
                best = Some((0, master_id.clone(), endpoint.clone()));
                break;
            }
            if gn.contains(&want_norm) || want_norm.contains(&gn) {
                let diff = gn.len().abs_diff(want_norm.len()) + 1;
                if best.as_ref().is_none_or(|(b, _, _)| diff < *b) {
                    best = Some((diff, master_id.clone(), endpoint.clone()));
                }
            }
        }
        if best.as_ref().is_some_and(|(score, _, _)| *score == 0) || games.len() < 15 {
            break;
        }
    }
    let Some((_, master_id, endpoint)) = best else {
        return Err(format!(
            "'{title_name}' was not found on {gamertag}'s public Exophase profile."
        ));
    };
    running(stop)?;
    let earned_url = if endpoint.starts_with("https://api.exophase.com/") {
        endpoint
    } else {
        format!("https://api.exophase.com/public/player/{player_id}/game/{master_id}/earned")
    };
    let er = http
        .get(&earned_url)
        .header("Accept", "application/json")
        .send()
        .map_err(|_| "Could not read earned achievements from Exophase.")?;
    if !er.status().is_success() {
        return Err(format!(
            "Exophase earned list returned HTTP {}.",
            er.status().as_u16()
        ));
    }
    let earned_text = er.text().unwrap_or_default();
    let unlocks = parse_exophase_earned(&earned_text);
    if unlocks.is_empty() {
        return Err(format!(
            "No unlocked achievements found for '{title_name}' on {gamertag}'s Exophase profile."
        ));
    }
    Ok(unlocks)
}

fn fetch_xbox_reference_unlocks(
    s: &Session,
    gamertag: &str,
    title_id: u32,
    legacy_360: bool,
    stop: &Stop,
) -> R<Vec<ReferenceUnlock>> {
    running(stop)?;
    if s.expired() {
        return Err(EXPIRED.into());
    }
    let c = client()?;
    let encoded: String = url::form_urlencoded::byte_serialize(gamertag.trim().as_bytes()).collect();
    let prof_url = format!(
        "https://profile.xboxlive.com/users/gt({encoded})/profile/settings?settings=Gamertag"
    );
    let prof = Wire::get(&c, &s.auth_header(), &prof_url, "2")?;
    let xuid = number(&prof["profileUsers"][0]["id"])
        .ok_or_else(|| format!("Xbox Live gamertag '{gamertag}' was not found."))?;
    running(stop)?;
    let (url, ver) = if legacy_360 {
        (
            format!(
                "https://achievements.xboxlive.com/users/xuid({xuid})/titleachievements?titleId={title_id}&maxItems=1000"
            ),
            "1",
        )
    } else {
        (
            format!(
                "https://achievements.xboxlive.com/users/xuid({xuid})/achievements?titleId={title_id}&maxItems=1000"
            ),
            "2",
        )
    };
    let doc = Wire::get(&c, &s.auth_header(), &url, ver)?;
    let list = doc
        .get("achievements")
        .and_then(V::as_array)
        .ok_or("Xbox Live returned no achievements for that gamertag and title.")?;
    let mut out = Vec::new();
    for a in list {
        let earned = a
            .get("progressState")
            .and_then(V::as_str)
            .is_some_and(|st| st.eq_ignore_ascii_case("Achieved"))
            || a.get("unlocked").and_then(V::as_bool) == Some(true)
            || a.get("unlockedOnline").and_then(V::as_bool) == Some(true);
        if !earned {
            continue;
        }
        let ts = a
            .pointer("/progression/timeUnlocked")
            .or_else(|| a.get("timeUnlocked"))
            .and_then(V::as_str)
            .and_then(parse_rfc3339_utc)
            .and_then(|d| d.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let id = a
            .get("id")
            .and_then(|v| v.as_str().map(str::to_owned).or_else(|| v.as_u64().map(|n| n.to_string())))
            .unwrap_or_default();
        let name = a
            .get("name")
            .and_then(V::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if !name.is_empty() || !id.is_empty() {
            out.push(ReferenceUnlock {
                id,
                name,
                timestamp: ts,
            });
        }
    }
    out.sort_by_key(|u| (u.timestamp == 0, u.timestamp));
    if out.is_empty() {
        return Err(format!(
            "{gamertag} has no unlocked achievements for title {title_id} on Xbox Live."
        ));
    }
    Ok(out)
}

pub fn fetch_reference_queue(
    session: Option<Arc<Session>>,
    gamertag: &str,
    title_id: u32,
    title_name: &str,
    legacy_360: bool,
    stop: &Stop,
) -> R<ReferenceQueueResult> {
    let gt = gamertag.trim();
    if gt.is_empty() || gt.len() > 64 {
        return Err("Enter an Xbox Gamertag first.".into());
    }
    match fetch_exophase_unlocks(gt, title_name, stop) {
        Ok(unlocks) => Ok(ReferenceQueueResult {
            title_id: title_id.to_string(),
            gamertag: gt.to_owned(),
            source: "exophase.com".into(),
            unlocks,
        }),
        Err(exo_err) => {
            if let Some(s) = session {
                if let Ok(unlocks) = fetch_xbox_reference_unlocks(&s, gt, title_id, legacy_360, stop)
                {
                    return Ok(ReferenceQueueResult {
                        title_id: title_id.to_string(),
                        gamertag: gt.to_owned(),
                        source: "Xbox Live".into(),
                        unlocks,
                    });
                }
            }
            Err(exo_err)
        }
    }
}
pub fn refresh_profile(s: &Session, stop: &Stop) -> R<(String, String, String)> {
    running(stop)?;
    if s.expired() {
        return Err(EXPIRED.into());
    }
    let me = Wire::get(&client()?, &s.auth_header(), PROFILE, "2")?;
    running(stop)?;
    refreshed_profile(&me, &s.uid)
}
fn refreshed_profile(me: &V, uid: &str) -> R<(String, String, String)> {
    let user = &me["profileUsers"][0];
    let tag = prop(user, "Gamertag");
    if number(&user["id"]).as_deref() != Some(uid) || tag.is_empty() {
        return Err("Xbox profile could not be verified.".into());
    }
    Ok((tag, prop(user, "Gamerscore"), profile_picture(user)))
}
fn fetch_history(w: &impl Wire, s: &Session, stop: &Stop) -> R<History> {
    running(stop)?;
    if s.expired() {
        return Err(EXPIRED.into());
    }
    let url = format!(
        "https://titlehub.xboxlive.com/users/xuid({})/titles/titleHistory/decoration/{TITLEHUB_DECORATION}?maxItems=10000",
        s.uid
    );
    // Only request the achievement summary. The extended decoration list
    // caused HTTP 400 even on accounts with working profile and title reads.
    let mut v = match w.get(&s.auth_header(), &url, "2") {
        Ok(v) => v,
        Err(e) if e.starts_with("Xbox read (400)") || e.starts_with("Xbox read (404)") => {
            running(stop)?;
            // This narrower API only lists games with achievement activity.
            // Keep the result labelled and never persist it over a full library.
            let rows = pages_v(w, s, "history/titles", "titles", None, "2", "200", stop)?;
            let mut h = convert_history(rows)?;
            h.progress_only = true;
            return Ok(h);
        }
        Err(e) => return Err(e),
    };
    running(stop)?;
    let mythics = v
        .pointer("/achievementSummary/mythicsUnlocked")
        .and_then(num);
    let V::Array(rows) = v.get_mut("titles").ok_or(BAD)?.take() else {
        return Err(BAD.into());
    };
    let raw_count = rows.len();
    let result = convert_history_with_summary(rows, mythics)?;
    debug_log(&format!(
        "titlehub raw_count={raw_count} titles_count={} configs_count={} contract=2",
        result.titles.len(),
        result.configs.len()
    ));
    Ok(result)
}
pub fn history(s: &Session, stop: &Stop) -> R<History> {
    fetch_history(&client()?, s, stop)
}
// Read the games Xbox makes visible to the signed-in user. A profile lookup
// must never fall back to the caller's own history or replace the library.
fn player_games(w:&impl Wire,s:&Session,name:&str,stop:&Stop)->R<Vec<Game>>{
    running(stop)?;
    if s.expired(){return Err(EXPIRED.into())}
    let name=name.trim();
    if name.is_empty() || name.chars().count()>32 || name.chars().any(|c|!(c.is_alphanumeric() || matches!(c,' '|'#'|'-'|'_'))){
        return Err("Enter a valid Xbox gamertag.".into())
    }
    let mut profile=url::Url::parse("https://profile.xboxlive.com").map_err(crate::err)?;
    profile.path_segments_mut().map_err(|_|"Invalid profile address.")?.extend(["users",&format!("gt({name})"),"profile","settings"]);
    profile.set_query(Some("settings=Gamertag"));
    let auth=s.auth_header();
    let record=w.get(&auth,profile.as_str(),"2")?;
    let users=record["profileUsers"].as_array().filter(|a|a.len()==1).ok_or("Profile not found or unavailable.")?;
    let id=number(&users[0]["id"]).ok_or("This profile is unavailable.")?;
    running(stop)?;
    let endpoint=format!("https://titlehub.xboxlive.com/users/xuid({id})/titles/titleHistory/decoration/{TITLEHUB_DECORATION}?maxItems=10000");
    let mut result=w.get(&auth,&endpoint,"2")?;
    running(stop)?;
    let V::Array(rows)=result["titles"].take() else {return Err("No visible game history for this player.".into())};
    if rows.is_empty(){return Ok(vec![])}
    Ok(convert_history(rows)?.titles)
}
pub fn visible_profile(s:&Session,name:&str,stop:&Stop)->R<Vec<Game>>{
    player_games(&client()?,s,name,stop)
}
#[derive(Default, Clone, Debug)]
pub struct AwardInfo {
    pub id: String,
    pub config: String,
    pub points: u32,
    pub caption: String,
    pub reward: String,
    pub image: Option<String>,
    pub percent: Option<i32>,
}

fn award_info(r:&V, done:bool, reward:u32) -> AwardInfo {
    let mut parts=Vec::<String>::new();
    if r["isSecret"]==true { parts.push("Secret".into()); }
    if done {
        if let Some(t)=r.pointer("/progression/timeUnlocked").or_else(||r.get("timeUnlocked")).and_then(V::as_str) {
            if let Some(date)=t.get(..10).filter(|d| d.as_bytes()[4]==b'-' && d.as_bytes()[7]==b'-'
                && d.bytes().enumerate().all(|(i,b)| matches!(i,4|7) || b.is_ascii_digit())
                && !d.starts_with("0001-") && !d.starts_with("1970-01-01")) {
                parts.push(format!("Unlocked {date}"));
            }
        }
    }
    if let Some(p)=r.pointer("/rarity/currentPercentage").and_then(|v|scalar(v).parse::<f64>().ok())
        .filter(|n| (0.0..=100.0).contains(n)) {
        let rare=r.pointer("/rarity/currentCategory").and_then(V::as_str).is_some_and(|s|s.eq_ignore_ascii_case("rare"));
        parts.push(format!("{}{p:.2}% of players", if rare{"Rare · "}else{""}));
    }
    let req=&r["progression"]["requirements"][0];
    let percent=if done {Some(100)} else {
        scalar(&req["current"]).parse::<f64>().ok().zip(scalar(&req["target"]).parse::<f64>().ok())
        .filter(|(c,t)| c.is_finite() && t.is_finite() && *c>=0.0 && *t>0.0)
        .map(|(c,t)| ((c/t)*100.).clamp(0.,100.) as i32)
    };
    let image=if !done && r["isSecret"]==true {None} else {
        r["mediaAssets"].as_array().into_iter().flatten()
          .find(|a| a["type"].as_str().is_some_and(|s|s.eq_ignore_ascii_case("Icon")))
          .and_then(|a|a["url"].as_str()).or_else(||r["imageUrl"].as_str())
          .filter(|u|u.len()<=4096).map(str::to_owned)
    };
    AwardInfo{id:scalar(&r["id"]),config:name(&r["serviceConfigId"]),points:reward,caption:parts.join("   ·   "),reward:format!("{reward} G"),image,percent}
}

pub struct ResultRows {
    pub awards: Vec<AwardInfo>,
    pub id: String,
    pub facts: Facts,
    pub totals: Option<(u32, u32, u32)>,
    pub scid: Option<String>,
    pub uses_events: bool,
}
pub(crate) const EMPTY_TITLE: &str = "Xbox returned no available achievements for this game.";
fn parse_achievements(id: u32, data: Vec<V>) -> R<ResultRows> {
    let mut earned = 0;
    let mut score = 0u32;
    let mut seen = HashSet::new();
    let mut facts = vec![];
    let mut config = None;
    let mut awards = vec![];
    let mut uses_events = false;
    for r in data {
        if let Some(a) = r["titleAssociations"].as_array() {
            if !a.is_empty() && !a.iter().any(|t| num(&t["id"]) == Some(id)) {
                return Err("Result belongs to another title.".into());
            }
        }
        if !r["titleId"].is_null() && num(&r["titleId"]) != Some(id) {
            return Err(BAD.into());
        }
        // Match C# DesktopModel.Map: skip timed Challenges.
        if name(&r["achievementType"]).eq_ignore_ascii_case("Challenge") {
            continue;
        }
        if let Some(reqs) = r.pointer("/progression/requirements").and_then(V::as_array) {
            if reqs.iter().any(|req| {
                req["id"]
                    .as_str()
                    .map(str::trim)
                    .is_some_and(|rid| !rid.is_empty() && rid != "00000000-0000-0000-0000-000000000000")
            }) {
                uses_events = true;
            }
        }
        let title = name(&r["name"]);
        let key = scalar(&r["id"]);
        let cfg = name(&r["serviceConfigId"]);
        if title.is_empty() || key.is_empty() {
            return Err(BAD.into());
        }
        if !seen.insert((cfg.clone(), key)) {
            continue;
        }
        if config.is_none() && guid(&cfg) {
            config = Some(cfg)
        }
        let reward = r["rewards"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|a| name(&a["type"]).eq_ignore_ascii_case("Gamerscore"))
            .and_then(|a| num(&a["value"]))
            .or_else(|| num(&r["gamerscore"]))
            .unwrap_or(0);
        let state = r["progressState"].as_str();
        let done = state == Some("Achieved") || r["unlocked"].as_bool() == Some(true);
        let value = if done {
            earned += 1;
            score = score.saturating_add(reward);
            "Earned".to_string()
        } else if state == Some("Null") || (state.is_none() && r["unlocked"].as_bool().is_none()) {
            "Unverified".to_string()
        } else if let Some(c) = r
            .pointer("/progression/requirements/0")
            .filter(|c| !c["current"].is_null() && !c["target"].is_null())
        {
            format!("{} / {}", scalar(&c["current"]), scalar(&c["target"]))
        } else {
            "Locked".into()
        };
        let desc = if done {
            name(&r["description"])
        } else if r["isSecret"] == true {
            "Hidden achievement".into()
        } else {
            let locked = name(&r["lockedDescription"]);
            if locked.is_empty() {
                name(&r["description"])
            } else {
                locked
            }
        };
        awards.push(award_info(&r,done,reward));
        facts.push((title, format!("{reward} G   ·   {desc}"), value));
    }
    if facts.is_empty() {
        return Err(EMPTY_TITLE.into());
    }
    Ok(ResultRows {
        awards,
        id: id.to_string(),
        totals: Some((earned, facts.len() as u32, score)),
        facts,
        scid: config,
        uses_events,
    })
}
pub fn achievements_for_title(
    s: &Session,
    id: u32,
    legacy_360: bool,
    stop: &Stop,
) -> R<ResultRows> {
    let (path, version) = if legacy_360 {
        ("titleachievements", "3")
    } else {
        ("achievements", "4")
    };
    parse_achievements(
        id,
        pages_v(&client()?, s, path, "achievements", Some(id), version, "1000", stop)?,
    )
}
pub struct Scan {
    pub rows: Vec<ResultRows>,
    pub issue: Option<String>,
    pub empty_title: Option<String>,
}
pub fn fill_missing(s: &Session, items: &[(u32, Reader)], stop: &Stop) -> R<Scan> {
    let c = client()?;
    scan_with_modes(&c, s, items, stop)
}
fn scan_with_modes<T:Copy + Into<Reader>>(c: &impl Wire, s: &Session, items: &[(u32, T)], stop: &Stop) -> R<Scan> {
    if items.is_empty() || items.len() > 5 || items.iter().any(|(id, _)| *id == 0) {
        return Err("Choose one to five games to check.".into());
    }
    let mut rows = vec![];
    for &(id, reader) in items {
        if !rows.is_empty() {
            for _ in 0..10 {
                running(stop)?;
                thread::sleep(Duration::from_millis(100));
            }
        }
        let result = readers::read_with(c,s,id,reader.into(),stop);
        match result {
            Ok(r) => rows.push(r),
            Err(e) if e == EMPTY_TITLE => {
                return Ok(Scan {
                    rows,
                    issue: Some(
                        "No achievements returned for one game. The next group will skip it."
                            .into(),
                    ),
                    empty_title: Some(id.to_string()),
                })
            }
            Err(e) if rows.is_empty() || e.contains("(401)") || e == EXPIRED || e == CANCEL => {
                return Err(e)
            }
            Err(e) => {
                return Ok(Scan {
                    rows,
                    issue: Some(e),
                    empty_title: None,
                })
            }
        }
    }
    running(stop)?;
    Ok(Scan {
        rows,
        issue: None,
        empty_title: None,
    })
}
#[cfg(test)]
fn scan_with(c: &impl Wire, s: &Session, ids: &[u32], stop: &Stop) -> R<Scan> {
    let items: Vec<(u32, bool)> = ids.iter().map(|&id| (id, false)).collect();
    scan_with_modes(c, s, &items, stop)
}
fn parse_stats(v: V) -> R<Facts> {
    let stats = v
        .pointer("/user/stats")
        .or_else(|| v.pointer("/stats"))
        .and_then(V::as_array)
        .ok_or(BAD)?;
    let rows: Facts = stats
        .iter()
        .filter_map(|s| {
            let key = name(&s["statname"]);
            (!key.is_empty()).then(|| (key, name(&s["type"]), scalar(&s["value"])))
        })
        .collect();
    if rows.is_empty() {
        return Err("No permitted statistics returned.".into());
    }
    Ok(rows)
}
pub fn stats(s: &Session, id: u32, scid: &str, keys: &str, stop: &Stop) -> R<ResultRows> {
    running(stop)?;
    if s.expired() {
        return Err(EXPIRED.into());
    }
    if !guid(scid) {
        return Err(
            "Load achievements for this game to identify its service configuration.".into(),
        );
    }
    let list = keys.split(',').map(str::trim).collect::<Vec<_>>();
    if list.len() > 20
        || list.iter().any(|n| {
            n.is_empty()
                || n.len() > 64
                || !n
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
    {
        return Err("Enter 1 to 20 comma-separated statistic names.".into());
    }
    let url = format!(
        "https://userstats.xboxlive.com/users/xuid({})/scids/{scid}/stats/{}",
        s.uid,
        list.join(",")
    );
    let v = Wire::get(&client()?, &s.auth_header(), &url, "1")?;
    if let Some(uid) = v.pointer("/user/xuid") {
        if number(uid).as_ref() != Some(&s.uid) {
            return Err(BAD.into());
        }
    }
    Ok(ResultRows {
        awards: vec![],
        id: id.to_string(),
        facts: parse_stats(v)?,
        totals: None,
        scid: None,
        uses_events: false,
    })
}

fn encode_url_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn raw_xbox_get(c: &Client, auth: &str, url: &str, contract: &str) -> R<(u16, String)> {
    let mut hv = HeaderValue::from_str(auth).map_err(|_| BAD.to_owned())?;
    hv.set_sensitive(true);
    let res = c
        .get(url)
        .header(AUTHORIZATION, hv)
        .header("x-xbl-contract-version", contract)
        .header("Accept", "application/json")
        .send()
        .map_err(|_| NETWORK.to_owned())?;
    let status = res.status().as_u16();
    let body = res.text().unwrap_or_default();
    Ok((status, body))
}

fn raw_xbox_post(c: &Client, auth: &str, url: &str, contract: &str, body: &V) -> R<(u16, String)> {
    let mut hv = HeaderValue::from_str(auth).map_err(|_| BAD.to_owned())?;
    hv.set_sensitive(true);
    let res = c
        .post(url)
        .header(AUTHORIZATION, hv)
        .header("x-xbl-contract-version", contract)
        .header("Accept", "application/json")
        .json(body)
        .send()
        .map_err(|_| NETWORK.to_owned())?;
    let status = res.status().as_u16();
    let text = res.text().unwrap_or_default();
    Ok((status, text))
}

fn raw_xbox_patch(c: &Client, auth: &str, url: &str, contract: &str, body: &V) -> R<(u16, String)> {
    let mut hv = HeaderValue::from_str(auth).map_err(|_| BAD.to_owned())?;
    hv.set_sensitive(true);
    let res = c
        .patch(url)
        .header(AUTHORIZATION, hv)
        .header("x-xbl-contract-version", contract)
        .header("Accept", "application/json")
        .json(body)
        .send()
        .map_err(|_| NETWORK.to_owned())?;
    let status = res.status().as_u16();
    let text = res.text().unwrap_or_default();
    Ok((status, text))
}

/// Automatically discover and load live Xbox stats (TitleHub, SCID raw stats, userstats batch)
/// merged with bundled/local stat catalogs.
pub fn load_title_stats(
    s: &Session,
    title_id: u32,
    game_name: &str,
    scid_hint: &str,
    events_dir: Option<&str>,
    saved_names: Vec<String>,
    stop: &Stop,
) -> R<crate::stats_editor::LoadedStats> {
    running(stop)?;
    if s.expired() {
        return Err(EXPIRED.into());
    }
    let id_str = title_id.to_string();
    let auth = s.auth_header();
    let c = client()?;

    let mut scid = scid_hint.trim().to_owned();
    let mut raw_parts: Vec<String> = Vec::new();

    // 1. Query TitleHub batch for this title (recovers SCID and TitleHub-visible stats)
    let title_url = format!(
        "https://titlehub.xboxlive.com/users/xuid({})/titles/batch/decoration/GamePass,TitleHistory,Achievement,Stats,detail,scid,alternateTitleId,titleRecord",
        s.uid
    );
    let title_body = json!({
        "pfns": null,
        "titleIds": [&id_str]
    });
    let mut titlehub_stats = Vec::new();
    if let Ok((code, body)) = raw_xbox_post(&c, &auth, &title_url, "2", &title_body) {
        debug_log(&format!("stage=stats-titlehub title={id_str} status={code}"));
        if (200..300).contains(&code) {
            if scid.is_empty() {
                if let Some(found) = crate::stats_editor::extract_titlehub_scid(&body, &id_str) {
                    scid = found;
                }
            }
            titlehub_stats = crate::stats_editor::extract_titlehub_visible_stats(&body, &id_str, &scid);
            raw_parts.push(format!("TitleHub HTTP {code} ({} stats)", titlehub_stats.len()));
        } else {
            raw_parts.push(format!("TitleHub HTTP {code}"));
        }
    }

    running(stop)?;

    // 2. Query all SCID stats if we have a valid SCID
    let mut raw_scid_stats = Vec::new();
    if guid(&scid) {
        let scid_url = format!(
            "https://userstats.xboxlive.com/users/xuid({})/scids/{scid}/stats",
            s.uid
        );
        if let Ok((code, body)) = raw_xbox_get(&c, &auth, &scid_url, "2") {
            debug_log(&format!("stage=stats-scid title={id_str} status={code}"));
            if (200..300).contains(&code) {
                raw_scid_stats = crate::stats_editor::extract_raw_title_stats(&body, &scid);
                raw_parts.push(format!("SCID stats HTTP {code} ({} stats)", raw_scid_stats.len()));
            } else {
                raw_parts.push(format!("SCID stats HTTP {code}"));
            }
        }
    }

    running(stop)?;

    // 3. Query userstats batch for candidate/catalog stat names (up to 80 names in 2 chunks of 40)
    let candidates = crate::workspace::prioritize(saved_names,
        crate::stats_editor::candidate_batch_stat_names(&id_str, game_name, events_dir));
    let mut batch_stats = Vec::new();
    for chunk in candidates.chunks(40).take(2) {
        running(stop)?;
        let stat_reqs: Vec<V> = chunk
            .iter()
            .map(|name| json!({"name": name, "titleid": &id_str}))
            .collect();
        let batch_body = json!({
            "arrangebyfield": "xuid",
            "xuids": [&s.uid],
            "stats": stat_reqs
        });
        if let Ok((code, body)) = raw_xbox_post(
            &c,
            &auth,
            "https://userstats.xboxlive.com/batch",
            "2",
            &batch_body,
        ) {
            debug_log(&format!("stage=stats-batch title={id_str} status={code}"));
            if (200..300).contains(&code) {
                let mut found = crate::stats_editor::extract_batch_stats(&body, &scid, &id_str);
                batch_stats.append(&mut found);
            }
        }
    }
    raw_parts.push(format!("Batch ({} stats)", batch_stats.len()));

    Ok(crate::stats_editor::merge_live_stats(
        &id_str,
        game_name,
        &scid,
        events_dir,
        titlehub_stats,
        raw_scid_stats,
        batch_stats,
        raw_parts.join(" · "),
    ))
}

/// Write a title-managed stat via `PATCH https://statswrite.xboxlive.com/stats/users/{xuid}/scids/{scid}`
/// with pre-write revision read and post-write readback verification (matches C# `WriteTitleStatWithDiagnosticsAsync`).
pub fn write_title_stat(
    s: &Session,
    title_id: &str,
    scid: &str,
    stat_name: &str,
    new_value: &str,
    stat_type: &str,
    current_value: &str,
    stop: &Stop,
) -> R<crate::stats_editor::StatWriteOutcome> {
    running(stop)?;
    if s.expired() {
        return Err(EXPIRED.into());
    }
    let scid = scid.trim();
    let stat_name = stat_name.trim();
    if !guid(scid) {
        return Err("A valid Service Config ID (SCID) is required to write title stats.".into());
    }
    if stat_name.is_empty() {
        return Err("Enter a stat name.".into());
    }
    let typed_val = crate::stats_editor::build_stat_value(new_value, stat_type, current_value)?;
    let auth = s.auth_header();
    let c = client()?;

    // Read previous revision (2xx or 404 allowed)
    let escaped = encode_url_segment(stat_name);
    let rev_url = format!(
        "https://userstats.xboxlive.com/users/xuid({})/scids/{scid}/stats/{escaped}?include=value,metadata",
        s.uid
    );
    let (rev_code, rev_body) = raw_xbox_get(&c, &auth, &rev_url, "2")?;
    if !(200..300).contains(&rev_code) && rev_code != 404 {
        return Err(format!("Stat revision check failed (HTTP {rev_code}); write not sent."));
    }
    let prev_rev = crate::stats_editor::extract_stat_revision(&rev_body);

    running(stop)?;

    // PATCH statswrite
    let write_url = format!(
        "https://statswrite.xboxlive.com/stats/users/{}/scids/{scid}",
        s.uid
    );
    let payload = crate::stats_editor::build_title_stat_write_body(stat_name, &typed_val, prev_rev);
    let (status, resp_body) = raw_xbox_patch(&c, &auth, &write_url, "4", &payload)?;
    debug_log(&format!("stage=stats-write-title stat={stat_name} status={status}"));

    if (200..300).contains(&status) {
        let mut status_label = "Accepted; refresh to verify".to_owned();
        let mut observed_value = None;
        let mut confirmed = false;
        if let Ok((rb_code, rb_body)) = raw_xbox_get(&c, &auth, &rev_url, "2") {
            if (200..300).contains(&rb_code) {
                if let Some(obs) = crate::stats_editor::extract_raw_title_stats(&rb_body, scid)
                    .into_iter()
                    .find(|r| r.name.eq_ignore_ascii_case(stat_name))
                {
                    if crate::stats_editor::stat_value_matches(&obs.value, &typed_val) {
                        status_label = "Verified".to_owned();
                        confirmed = true;
                    }
                    observed_value = Some(obs.value);
                }
            }
        }
        return Ok(crate::stats_editor::StatWriteOutcome {
            title_id: title_id.to_owned(),
            stat_name: stat_name.to_owned(),
            status_label: status_label.clone(),
            observed_value,
            confirmed,
            unsupported: false,
            message: format!("{stat_name}: {status_label}"),
            event_token: None,
        });
    }

    let unsupported = matches!(status, 400 | 403 | 404 | 405 | 422);
    let status_label = if unsupported {
        "Not Supported".to_owned()
    } else {
        format!("HTTP {status}")
    };
    let preview: String = resp_body.trim().chars().take(140).collect();
    let msg = if preview.is_empty() {
        format!("Stat write failed for {stat_name} (HTTP {status}).")
    } else {
        format!("Stat write failed for {stat_name} (HTTP {status}): {preview}")
    };
    Ok(crate::stats_editor::StatWriteOutcome {
        title_id: title_id.to_owned(),
        stat_name: stat_name.to_owned(),
        status_label,
        observed_value: None,
        confirmed: false,
        unsupported,
        message: msg,
        event_token: None,
    })
}

/// Submit an event-based stat update via OneCollector using the shared `XBL3.0 x=` event token
/// with automatic single-retry event token recovery.
pub fn write_event_stat(
    s: &Session,
    title_id: &str,
    stat_name: &str,
    new_value: &str,
    stat_type: &str,
    current_value: &str,
    events_dir: Option<&str>,
    cached_event_token: Option<Arc<Xbl3Credential>>,
    saved_login: Option<(&str, &str)>,
    stop: &Stop,
) -> R<crate::stats_editor::StatWriteOutcome> {
    running(stop)?;
    if s.expired() {
        return Err(EXPIRED.into());
    }
    let payloads = crate::stats_editor::build_event_stat_payloads(
        title_id,
        &s.uid,
        stat_name,
        new_value,
        stat_type,
        current_value,
        events_dir,
    )?;
    let c = client()?;
    let session_auth = s.auth_header();
    let mut fresh_token: Option<Xbl3Credential> = None;
    let active_event_token = std::cell::RefCell::new(
        cached_event_token.filter(|tok| tok.is_usable(Duration::from_secs(60))),
    );

    for body in payloads {
        running(stop)?;
        run_event_unlock_recovery(
            true,
            || {
                let guard = active_event_token.borrow();
                let tok = guard.as_ref().ok_or(UnlockError::MissingEventToken)?;
                if !tok.is_usable(Duration::from_secs(60)) {
                    return Err(UnlockError::MissingEventToken);
                }
                c.post_event_unlock(
                    &session_auth,
                    &tok.tickets_header_value(),
                    ONE_COLLECTOR,
                    body.clone(),
                )
                .map(|_| true)
            },
            |stop| match acquire_event_token(s, saved_login, stop) {
                Ok(cred) => {
                    let shared = Arc::new(Xbl3Credential {
                        uhs: cred.uhs.clone(),
                        not_after: cred.not_after,
                        token: cred.token.clone(),
                    });
                    *active_event_token.borrow_mut() = Some(shared);
                    fresh_token = Some(cred);
                    Ok(true)
                }
                Err(_) => Ok(false),
            },
            stop,
        )
        .map_err(|e| e.to_string())?;
    }

    Ok(crate::stats_editor::StatWriteOutcome {
        title_id: title_id.to_owned(),
        stat_name: stat_name.to_owned(),
        status_label: "Submitted; refresh to verify".to_owned(),
        observed_value: None,
        confirmed: false,
        unsupported: false,
        message: format!("Submitted event stat '{stat_name}'. Refresh to verify."),
        event_token: fresh_token,
    })
}
pub struct Product {
    pub id: String,
    pub market: String,
    pub title_id: Option<String>,
    pub title: String,
    pub details: Facts,
}
pub fn product_id(s: &str) -> R<String> {
    let s = s.trim();
    if s.len() == 12 && s.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Ok(s.to_ascii_uppercase());
    }
    if let Ok(url) = url::Url::parse(s) {
        if url.scheme() == "https"
            && matches!(
                url.host_str(),
                Some("xbox.com" | "www.xbox.com" | "apps.microsoft.com" | "www.microsoft.com")
            )
        {
            if let Some(mut parts) = url.path_segments() {
                if let Some(id) = parts.find(|s| {
                    s.len() == 12
                        && s.bytes().all(|b| b.is_ascii_alphanumeric())
                        && b"9BCDFGHJKLMNPQRSTVWXZ".contains(&b_or_zero(s))
                        && s.bytes().any(|c| c.is_ascii_digit())
                }) {
                    return Ok(id.to_ascii_uppercase());
                }
            }
        }
    }
    Err("Paste a public Xbox Store link or a 12-character product ID.".into())
}
fn b_or_zero(s: &str) -> u8 {
    s.as_bytes()
        .first()
        .copied()
        .unwrap_or_default()
        .to_ascii_uppercase()
}
pub fn product_market(input:&str) -> String {
    if let Ok(url) = url::Url::parse(input.trim()) {
        for part in url.path().split('/') {
            let b=part.as_bytes();
            if b.len()==5 && b[2]==b'-' && b[..2].iter().chain(b[3..].iter()).all(|v|v.is_ascii_alphabetic()) {
                return part[3..].to_ascii_uppercase();
            }
        }
    }
    "US".to_string()
}

impl Product {
    pub fn matches_input(&self, text:&str) -> bool {
        product_id(text).as_deref()==Ok(self.id.as_str()) && product_market(text)==self.market
    }
}

pub fn store(input: &str, stop: &Stop) -> R<Product> {
    running(stop)?;
    let id = product_id(input)?;
    let market=product_market(input);
    let v = response(
        client()?
            .get("https://displaycatalog.mp.microsoft.com/v7.0/products")
            .query(&[
                ("bigIds", id.as_str()),
                ("market", market.as_str()),
                ("languages", "en-US"),
            ]),
        "Microsoft Store",
    )?;
    running(stop)?;
    store_product(id,market,&v)
}
fn store_product(id:String, market:String, v:&V) -> R<Product> {
    let p = if v["Product"].is_object(){&v["Product"]}else{&v["Products"][0]};
    if p["ProductId"].as_str() != Some(id.as_str()) {
        return Err("No matching Microsoft Store product.".into());
    }
    let prop = &p["LocalizedProperties"][0];
    let title = name(&prop["ProductTitle"]);
    if title.is_empty() {
        return Err(BAD.into());
    }
    let mut details = vec![("Product ID".into(), id.clone(), name(&p["ProductKind"]))];
    for (k, t) in [
        ("PublisherName", "Publisher"),
        ("DeveloperName", "Developer"),
        ("ShortDescription", "Summary"),
    ] {
        let value = name(&prop[k]);
        if !value.is_empty() {
            details.push((t.into(), value, "".into()))
        }
    }
    let mut ids = std::collections::BTreeSet::<u32>::new();
    let mut add = |value:&V| {
        let v = value.as_str().map(str::to_owned).or_else(||value.as_u64().map(|n|n.to_string())).unwrap_or_default();
        if v.bytes().all(|b|b.is_ascii_digit()) {
            if let Ok(n)=v.parse::<u32>() {if n!=0 {ids.insert(n);}}
        }
    };
    for a in p["AlternateIds"].as_array().into_iter().flatten() {
        if a["IdType"].as_str().is_some_and(|s| s.eq_ignore_ascii_case("XboxTitleId")){add(&a["Value"]);}
    }
    add(&p["Properties"]["XboxLiveTitleId"]);
    let title_id=(ids.len()==1).then(||ids.first().unwrap().to_string());
    let explanation = match &title_id {
        Some(id)=>id.clone(),
        None if ids.is_empty()=>"No published Xbox title ID".to_owned(),
        None=>"Multiple title IDs. Choose an individual game.".to_owned(),
    };
    details.insert(1, ("Xbox title ID".into(),explanation,market.clone()));
    if let Some(list) = p["Properties"]["Categories"].as_array() {
        let text = list.iter().map(name).collect::<Vec<_>>().join(", ");
        if !text.is_empty() {
            details.push(("Categories".into(), text, "".into()))
        }
    }
    Ok(Product { id, title, details,market,title_id })
}
#[cfg(test)]
mod product_cases {
    use super::*;
    #[test]
    fn market_alternate_ids_and_ambiguity() {
        let raw="https://www.xbox.com/en-IE/games/store/thing/9NKX70BBCDRN";
        assert_eq!(product_market(raw),"IE");
        assert_eq!(product_market("9NKX70BBCDRN"),"US");
        let run=|p:&V|store_product(product_id(raw).unwrap(),product_market(raw),p).unwrap();
        let mut v=serde_json::json!({"Product":{"ProductId":"9NKX70BBCDRN","LocalizedProperties":[{"ProductTitle":"Sample"}],"AlternateIds":[{"IdType":"xBoXtitleid","Value":"42"},{"IdType":"XboxTitleId","Value":42},{"IdType":"Other","Value":34},{"IdType":"XboxTitleId","Value":0},{"IdType":"XboxTitleId","Value":"99999999999"}]}});
        let p=run(&v);assert!(p.matches_input(raw));assert!(!p.matches_input("9NKX70BBCDRN"));
        assert!(!p.matches_input("9PP5G1F0C2B6"));assert_eq!(p.title_id.as_deref(),Some("42"));
        v["Product"]["Properties"]=serde_json::json!({"XboxLiveTitleId":72});
        assert!(run(&v).title_id.is_none());
        v["Product"]["AlternateIds"]=V::Null;
        assert_eq!(run(&v).title_id.as_deref(),Some("72"));
        v["Product"]["Properties"]=V::Null;assert!(run(&v).title_id.is_none());
    }
}
/// Catalogue of confirmed per-title unlock methods (`true` = event-based, `false` = title-managed).
/// Matches `SharedUnlockMethods.cs` (schemaVersion 1, max 2 MB, max 20,000 entries).
#[derive(Clone, Default, Debug)]
pub struct SharedUnlockMethods {
    methods: HashMap<String, bool>,
}

impl SharedUnlockMethods {
    pub fn session_export(&self) -> R<V> {
        if self.methods.is_empty() {
            return Err("No observed methods yet. Read a game's achievements first.".into());
        }
        serde_json::from_str(&Self::export(&self.methods)?).map_err(|_| "Invalid support catalogue.".to_string())
    }
    pub const MAX_BYTES: usize = 2_097_152;
    pub const MAX_ENTRIES: usize = 20_000;

    pub fn count(&self) -> usize {
        self.methods.len()
    }

    pub fn find(&self, title_id: &str) -> Option<bool> {
        self.methods.get(title_id).copied()
    }

    pub fn insert(&mut self, title_id: impl Into<String>, event_based: bool) -> R<()> {
        let key = title_id.into();
        let parsed = key
            .parse::<u32>()
            .ok()
            .filter(|&n| n != 0 && key == n.to_string())
            .ok_or("Invalid confirmed game type.")?;
        if self.methods.len() >= Self::MAX_ENTRIES && !self.methods.contains_key(&parsed.to_string())
        {
            return Err("Support catalogue exceeds limit.".into());
        }
        self.methods.insert(key, event_based);
        Ok(())
    }

    pub fn parse(json: &str) -> R<HashMap<String, bool>> {
        if json.len() > Self::MAX_BYTES {
            return Err("Support catalogue exceeds limit.".into());
        }
        let doc: V = serde_json::from_str(json).map_err(|_| "Invalid support catalogue.")?;
        if doc.get("schemaVersion").and_then(V::as_i64) != Some(1) {
            return Err("Invalid support catalogue.".into());
        }
        let Some(map) = doc.get("methods").and_then(V::as_object) else {
            return Err("Invalid support catalogue.".into());
        };
        let mut out = HashMap::with_capacity(map.len().min(Self::MAX_ENTRIES));
        for (k, v) in map {
            if out.len() >= Self::MAX_ENTRIES {
                return Err("Invalid confirmed game type.".into());
            }
            let Ok(num_id) = k.parse::<u32>() else {
                return Err("Invalid confirmed game type.".into());
            };
            if num_id == 0 || k != &num_id.to_string() {
                return Err("Invalid confirmed game type.".into());
            }
            let Some(flag) = v.as_bool() else {
                return Err("Invalid confirmed game type.".into());
            };
            if out.insert(k.clone(), flag).is_some() {
                return Err("Invalid confirmed game type.".into());
            }
        }
        Ok(out)
    }

    pub fn from_json(json: &str) -> R<Self> {
        Ok(Self {
            methods: Self::parse(json)?,
        })
    }

    pub fn export(confirmed: &HashMap<String, bool>) -> R<String> {
        let mut keys: Vec<&String> = confirmed.keys().collect();
        keys.sort();
        let mut ordered = serde_json::Map::with_capacity(keys.len());
        for k in keys {
            ordered.insert(k.clone(), V::Bool(confirmed[k]));
        }
        let text = serde_json::to_string(&json!({
            "schemaVersion": 1,
            "methods": ordered
        }))
        .map_err(|_| "Invalid support catalogue.")?;
        Self::parse(&text)?;
        Ok(text)
    }
}

#[test]
fn session_export_contains_only_confirmed_rows() {
    let mut m = SharedUnlockMethods::default();
    assert!(m.session_export().is_err());
    m.insert("123",false).unwrap();
    m.insert("42",true).unwrap();
    assert_eq!(m.session_export().unwrap(),json!({"schemaVersion":1,"methods":{"42":true,"123":false}}));
}

/// Errors returned by unlock requests, distinguishing token failures for `EventUnlockRecovery`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnlockError {
    MissingEventToken,
    Unauthorized(u16, String),
    Http(u16, String),
    Cancelled,
    Other(String),
}

impl UnlockError {
    pub fn is_token_failure(&self) -> bool {
        matches!(
            self,
            UnlockError::MissingEventToken | UnlockError::Unauthorized(_, _)
        )
    }
}

impl std::fmt::Display for UnlockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UnlockError::MissingEventToken => write!(f, "No events token is configured."),
            UnlockError::Unauthorized(code, msg) => write!(f, "Unlock authorization failed ({code}). {msg}"),
            UnlockError::Http(code, msg) => write!(f, "Unlock request failed (HTTP {code}). {msg}"),
            UnlockError::Cancelled => write!(f, "{CANCEL}"),
            UnlockError::Other(msg) => write!(f, "{msg}"),
        }
    }
}

/// Port of `EventUnlockRecovery.RunAsync`: retries exactly once after refreshing a failed/missing token.
pub fn run_event_unlock_recovery<SendFn, RefreshFn>(
    enabled: bool,
    mut send: SendFn,
    mut refresh: RefreshFn,
    stop: &Stop,
) -> Result<bool, UnlockError>
where
    SendFn: FnMut() -> Result<bool, UnlockError>,
    RefreshFn: FnMut(&Stop) -> Result<bool, UnlockError>,
{
    if stop.load(Ordering::Acquire) {
        return Err(UnlockError::Cancelled);
    }
    match send() {
        Ok(v) => Ok(v),
        Err(err) if enabled && err.is_token_failure() => {
            let refreshed = refresh(stop).unwrap_or(false);
            if stop.load(Ordering::Acquire) {
                return Err(UnlockError::Cancelled);
            }
            if !refreshed {
                return Err(UnlockError::Other(
                    "Event token refresh was unavailable. The achievement was not retried.".into(),
                ));
            }
            send() // Exactly one retry; further failures go to normal retry controls.
        }
        Err(err) => Err(err),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AchievementProgressSnapshot {
    pub state: String,
    pub progress: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AchievementVerificationResult {
    pub confirmed: bool,
    pub progress: String,
    pub reads: usize,
}

/// Read-only verification matching `AchievementUnlockVerifier.VerifyAsync`.
/// Collector acceptance and numeric targets alone never confirm an unlock.
pub fn verify_achievement_unlock_with<ReadFn, DelayFn>(
    mut read: ReadFn,
    stop: &Stop,
    mut delay: DelayFn,
) -> R<AchievementVerificationResult>
where
    ReadFn: FnMut(&Stop) -> R<Option<AchievementProgressSnapshot>>,
    DelayFn: FnMut(Duration, &Stop) -> R<()>,
{
    const PAUSES: [u64; 5] = [0, 2, 4, 8, 12];
    let mut progress = "Xbox progress unavailable".to_owned();
    let mut reads = 0usize;
    let deadline = Instant::now() + Duration::from_secs(45);
    for seconds in PAUSES {
        running(stop)?;
        if Instant::now() >= deadline {
            break;
        }
        if seconds > 0 {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let wait = Duration::from_secs(seconds).min(remaining);
            match delay(wait, stop) {
                Ok(()) => {}
                Err(e) if stop.load(Ordering::Acquire) => return Err(e),
                Err(_) => break,
            }
        }
        running(stop)?;
        match read(stop) {
            Ok(snapshot) => {
                reads += 1;
                if let Some(snap) = snapshot {
                    progress = snap.progress;
                    if snap.state.eq_ignore_ascii_case("Achieved") {
                        return Ok(AchievementVerificationResult {
                            confirmed: true,
                            progress,
                            reads,
                        });
                    }
                }
            }
            Err(e) if stop.load(Ordering::Acquire) => return Err(e),
            Err(_) => break,
        }
    }
    running(stop)?;
    Ok(AchievementVerificationResult {
        confirmed: false,
        progress,
        reads,
    })
}

fn sleep_cancellable(duration: Duration, stop: &Stop) -> R<()> {
    let end = Instant::now() + duration;
    while Instant::now() < end {
        running(stop)?;
        let step = end
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(100));
        if !step.is_zero() {
            thread::sleep(step);
        }
    }
    running(stop)
}

#[allow(dead_code)]
pub fn verify_achievement_unlock(
    s: &Session,
    title_id: u32,
    legacy_360: bool,
    achievement_id: &str,
    stop: &Stop,
) -> R<AchievementVerificationResult> {
    verify_achievement_unlock_with(
        |stop| {
            let rows = achievements_for_title(s, title_id, legacy_360, stop)?;
            let found = rows
                .awards
                .iter()
                .zip(rows.facts.iter())
                .find(|(a, _)| a.id == achievement_id)
                .map(|(_, f)| AchievementProgressSnapshot {
                    state: if f.2 == "Earned" {
                        "Achieved".to_owned()
                    } else {
                        f.2.clone()
                    },
                    progress: f.2.clone(),
                });
            Ok(found)
        },
        stop,
        sleep_cancellable,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnlockMethod {
    TitleManaged,
    EventBased,
}

#[derive(Clone, Debug)]
pub struct UnlockRequest {
    pub title_id: u32,
    pub scid: String,
    pub achievement_id: String,
    pub achievement_name: String,
    pub legacy_360: bool,
    pub method: UnlockMethod,
    pub method_confirmed: bool,
    pub event_payloads: Vec<V>,
}

#[derive(Debug)]
#[allow(dead_code)]
pub struct UnlockOutcome {
    pub key: String,
    pub title_id: String,
    pub achievement_id: String,
    pub achievement_name: String,
    pub submitted: bool,
    pub confirmed: bool,
    pub progress: String,
    pub reads: usize,
    pub event_token: Option<Xbl3Credential>,
    pub event_fallback_used: bool,
    pub message: String,
}

pub(crate) trait UnlockWire {
    fn put_achievement_progress(&self, auth: &str, url: &str, body: V) -> Result<u16, UnlockError>;
    fn post_event_unlock(
        &self,
        auth: &str,
        tickets: &str,
        url: &str,
        body: V,
    ) -> Result<u16, UnlockError>;
}

fn authxtoken_header(auth: &str) -> String {
    if let Some(rest) = auth.strip_prefix("XBL3.0 x=") {
        if let Some((uhs, token)) = rest.split_once(';') {
            if !uhs.is_empty() && uhs.bytes().all(|b| b.is_ascii_digit()) {
                return format!("XBL3.0 x=-;{token}");
            }
        }
    }
    auth.to_owned()
}

fn check_event_collector_body(status: u16, text: &str) -> Result<(), UnlockError> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > 65_536 {
        return Ok(());
    }
    let Ok(root) = serde_json::from_str::<V>(trimmed) else {
        return Ok(());
    };
    let Some(obj) = root.as_object() else {
        return Ok(());
    };
    let token_fail = obj
        .get("TokenCrackingFailure")
        .is_some_and(|v| !v.is_null() && *v != V::Bool(false));
    if token_fail {
        return Err(UnlockError::Unauthorized(
            status,
            "Event token failed collector validation (TokenCrackingFailure).".into(),
        ));
    }
    let acc = obj.get("acc").and_then(V::as_i64);
    let rej = obj.get("rej").and_then(V::as_i64);
    let explicit_rej = obj.get("efi").and_then(V::as_object).is_some_and(|efi| {
        efi.values().any(|v| {
            v.as_str() == Some("all")
                || v.as_array().is_some_and(|a| !a.is_empty())
        })
    });
    if explicit_rej || rej.is_some_and(|n| n > 0) || acc == Some(0) {
        return Err(UnlockError::Http(
            status,
            format!(
                "Telemetry collector rejected event (acc={}, rej={}).",
                acc.map(|n| n.to_string()).unwrap_or_else(|| "?".into()),
                rej.map(|n| n.to_string()).unwrap_or_else(|| "?".into())
            ),
        ));
    }
    Ok(())
}

fn summarize_http_body(body: &str) -> String {
    let single_line: String = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if single_line.is_empty() {
        return String::new();
    }
    let mut out: String = single_line.chars().take(240).collect();
    if single_line.chars().count() > 240 {
        out.push('…');
    }
    out
}

fn with_body_snippet(prefix: &str, body: &str) -> String {
    let snippet = summarize_http_body(body);
    if snippet.is_empty() {
        prefix.to_owned()
    } else {
        format!("{prefix} {snippet}")
    }
}

impl UnlockWire for Client {
    fn put_achievement_progress(&self, auth: &str, url: &str, body: V) -> Result<u16, UnlockError> {
        let mut hv = HeaderValue::from_str(auth).map_err(|_| UnlockError::Other(BAD.into()))?;
        hv.set_sensitive(true);
        let res = Client::post(self, url)
            .header(AUTHORIZATION, hv)
            .header("x-xbl-contract-version", "2")
            .header("Accept", "application/json")
            .header("Accept-Language", locale())
            .header("User-Agent", "XboxServicesAPI/2021.10.20211005.0 c")
            .json(&body)
            .send()
            .map_err(|_| UnlockError::Other(format!("Achievement unlock. {NETWORK}")))?;
        let status = res.status().as_u16();
        let resp_body = res.text().unwrap_or_default();
        debug_log(&format!(
            "stage=unlock-title-managed status={status} body={}",
            summarize_http_body(&resp_body)
        ));
        match status {
            200 | 204 | 304 => Ok(status),
            401 | 403 => Err(UnlockError::Unauthorized(
                status,
                with_body_snippet("Xbox refused achievement update authorization.", &resp_body),
            )),
            _ => Err(UnlockError::Http(
                status,
                with_body_snippet("Xbox rejected the achievement progress update.", &resp_body),
            )),
        }
    }

    fn post_event_unlock(
        &self,
        auth: &str,
        tickets: &str,
        url: &str,
        body: V,
    ) -> Result<u16, UnlockError> {
        let authx = authxtoken_header(auth);
        let mut auth_hv =
            HeaderValue::from_str(&authx).map_err(|_| UnlockError::Other(BAD.into()))?;
        auth_hv.set_sensitive(true);
        let mut tick_hv =
            HeaderValue::from_str(tickets).map_err(|_| UnlockError::Other(BAD.into()))?;
        tick_hv.set_sensitive(true);
        let payload = body.to_string();
        let res = Client::post(self, url)
            .header("user-agent", "MSDW")
            .header("cache-control", "no-cache")
            .header("accept", "application/json")
            .header("reliability-mode", "standard")
            .header(
                "client-version",
                "EUTC-Windows-C++-no-10.0.22621.3296.amd64fre.ni_release.220506-1250-no",
            )
            .header(
                "apikey",
                "0890af88a9ed4cc886a14f5e174a2827-9de66c5e-f867-43a8-a7b8-e0ddd481cca4-7548,95c1f21d6cb047a09e7b423c1cb2222e-9965f07b-54fa-498e-9727-9e8d24dec39e-7027",
            )
            .header("Client-Id", "NO_AUTH")
            .header("authxtoken", auth_hv)
            .header("tickets", tick_hv)
            .header("Content-Type", "application/x-json-stream")
            .body(payload)
            .send()
            .map_err(|_| UnlockError::Other(format!("Event unlock. {NETWORK}")))?;
        let status = res.status().as_u16();
        let resp_body = res.text().unwrap_or_default();
        debug_log(&format!(
            "stage=unlock-event status={status} body={}",
            summarize_http_body(&resp_body)
        ));
        match status {
            200..=299 => {
                check_event_collector_body(status, &resp_body)?;
                Ok(status)
            }
            401 | 403 => Err(UnlockError::Unauthorized(
                status,
                with_body_snippet("Event token was rejected by Xbox.", &resp_body),
            )),
            _ => Err(UnlockError::Http(
                status,
                with_body_snippet("Xbox events collector did not accept the request.", &resp_body),
            )),
        }
    }
}

pub(crate) fn unlock_achievement_with<TitleAuthFn, EventFallbackFn, RefreshFn, ReadFn, DelayFn>(
    w: &impl UnlockWire,
    s: &Session,
    req: &UnlockRequest,
    key: &str,
    cached_event_token: Option<Arc<Xbl3Credential>>,
    title_auth_override: Option<SandboxAuth>,
    mut refresh_title_auth: TitleAuthFn,
    mut load_event_fallback: EventFallbackFn,
    mut refresh_event_token: RefreshFn,
    read_progress: ReadFn,
    delay: DelayFn,
    stop: &Stop,
) -> R<UnlockOutcome>
where
    TitleAuthFn: FnMut(Option<&str>, &Stop) -> R<SandboxAuth>,
    EventFallbackFn: FnMut(&Stop) -> R<Vec<V>>,
    RefreshFn: FnMut(&Stop) -> R<Xbl3Credential>,
    ReadFn: FnMut(&Stop) -> R<Option<AchievementProgressSnapshot>>,
    DelayFn: FnMut(Duration, &Stop) -> R<()>,
{
    running(stop)?;
    if s.expired() {
        return Err(EXPIRED.into());
    }
    if req.title_id == 0 || req.achievement_id.trim().is_empty() {
        return Err("Choose a valid achievement to unlock.".into());
    }
    let session_auth = s.auth_header();
    let mut fresh_token: Option<Xbl3Credential> = None;
    let mut event_fallback_used = false;
    let active_event_token = std::cell::RefCell::new(
        cached_event_token.filter(|tok| tok.is_usable(Duration::from_secs(60))),
    );

    let mut send_event_bodies = |bodies: Vec<V>| -> R<()> {
        for body in bodies {
            run_event_unlock_recovery(
                true,
                || {
                    let guard = active_event_token.borrow();
                    let tok = guard.as_ref().ok_or(UnlockError::MissingEventToken)?;
                    if !tok.is_usable(Duration::from_secs(60)) {
                        return Err(UnlockError::MissingEventToken);
                    }
                    w.post_event_unlock(
                        &session_auth,
                        &tok.tickets_header_value(),
                        ONE_COLLECTOR,
                        body.clone(),
                    )
                    .map(|_| true)
                },
                |stop| match refresh_event_token(stop) {
                    Ok(cred) => {
                        let shared = Arc::new(Xbl3Credential {
                            uhs: cred.uhs.clone(),
                            not_after: cred.not_after,
                            token: cred.token.clone(),
                        });
                        *active_event_token.borrow_mut() = Some(shared);
                        fresh_token = Some(cred);
                        Ok(true)
                    }
                    Err(_) => Ok(false),
                },
                stop,
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(())
    };

    let submitted = match req.method {
        UnlockMethod::TitleManaged => {
            if !guid(&req.scid) {
                return Err(
                    "Load achievements for this game to identify its service configuration.".into(),
                );
            }
            let url = format!(
                "https://achievements.xboxlive.com/users/xuid({})/achievements/{}/update",
                s.uid, req.scid
            );
            let body = json!({
                "action": "progressUpdate",
                "serviceConfigId": req.scid,
                "titleId": req.title_id.to_string(),
                "userId": s.uid,
                "achievements": [
                    {
                        "id": req.achievement_id,
                        "percentComplete": "100"
                    }
                ]
            });
            let (initial_auth, mut auth_source, mut auth_sandbox) = match title_auth_override
                .filter(|a| {
                    a.cred.is_usable(Duration::from_secs(60))
                        && sandbox_auth_matches_session(a, &s.uid, &session_auth)
                }) {
                Some(a) => (Secret::new(a.cred.header_value()), a.source, a.sandbox),
                None => (
                    Secret::new(session_auth.to_string()),
                    if s.sisu_authorized {
                        "session-sisu"
                    } else {
                        "session-user-only"
                    },
                    "RETAIL".to_owned(),
                ),
            };
            debug_log(&format!(
                "stage=unlock-title-attempt attempt=1 auth_source={auth_source} sandbox={auth_sandbox} sisu_session={} method_confirmed={} title_id={}",
                s.sisu_authorized, req.method_confirmed, req.title_id
            ));
            let first_res = w.put_achievement_progress(&initial_auth, &url, body.clone());
            match first_res {
                Ok(_) => true,
                Err(UnlockError::Http(412, msg)) => {
                    // HTTP 412 ("does not have access to the sandbox"): acquire a distinct
                    // RETAIL-authorized XSTS token (Xbox PC App / Device-bound) once and never reuse initial_auth.
                    let mut final_412_msg = msg;
                    let mut succeeded = false;
                    let mut upgrade_reason: Option<String> = None;
                    match refresh_title_auth(Some(initial_auth.as_str()), stop) {
                        Ok(up) => {
                            let upgraded = Secret::new(up.cred.header_value());
                            if !up.cred.is_usable(Duration::from_secs(60)) {
                                debug_log(&format!(
                                    "stage=unlock-412-upgrade-skipped reason=expired auth_source={} sandbox={}",
                                    up.source, up.sandbox
                                ));
                                upgrade_reason =
                                    Some(format!("upgrade=skipped:expired ({})", up.source));
                            } else if !sandbox_auth_matches_session(&up, &s.uid, &session_auth) {
                                debug_log(&format!(
                                    "stage=unlock-412-upgrade-skipped reason=account-mismatch auth_source={} sandbox={}",
                                    up.source, up.sandbox
                                ));
                                upgrade_reason = Some(format!(
                                    "upgrade=skipped:account-mismatch ({})",
                                    up.source
                                ));
                            } else if upgraded.as_str() == initial_auth.as_str() {
                                debug_log(&format!(
                                    "stage=unlock-412-upgrade-skipped reason=same-token auth_source={} sandbox={}",
                                    up.source, up.sandbox
                                ));
                                upgrade_reason =
                                    Some(format!("upgrade=skipped:same-token ({})", up.source));
                            } else {
                                auth_source = up.source;
                                auth_sandbox = up.sandbox;
                                debug_log(&format!(
                                    "stage=unlock-title-attempt attempt=2 auth_source={auth_source} sandbox={auth_sandbox} method_confirmed={} title_id={}",
                                    req.method_confirmed, req.title_id
                                ));
                                match w.put_achievement_progress(&upgraded, &url, body) {
                                    Ok(_) => succeeded = true,
                                    Err(UnlockError::Http(412, retry_msg)) => {
                                        upgrade_reason = Some(format!(
                                            "upgrade=retried:{auth_source}({auth_sandbox}):412"
                                        ));
                                        final_412_msg = retry_msg;
                                    }
                                    Err(e) => return Err(e.to_string()),
                                }
                            }
                        }
                        Err(e) => {
                            debug_log(&format!(
                                "stage=unlock-412-upgrade-failed auth_source={auth_source} sandbox={auth_sandbox} err={e}"
                            ));
                            upgrade_reason = Some(format!("upgrade=failed:{e}"));
                        }
                    }
                    let reason_part = upgrade_reason
                        .as_deref()
                        .map(|r| format!("; {r}"))
                        .unwrap_or_default();
                    if succeeded {
                        true
                    } else if !req.method_confirmed {
                        debug_log(&format!(
                            "stage=unlock-412-unconfirmed-title auth_source={auth_source} sandbox={auth_sandbox}{reason_part} title_id={}",
                            req.title_id
                        ));
                        match load_event_fallback(stop) {
                            Ok(bodies) if !bodies.is_empty() => {
                                debug_log(&format!(
                                    "stage=unlock-412-event-fallback title_id={} payloads={}",
                                    req.title_id,
                                    bodies.len()
                                ));
                                send_event_bodies(bodies)?;
                                event_fallback_used = true;
                                true
                            }
                            _ => {
                                return Err(format!(
                                    "{} [auth={auth_source}, sandbox={auth_sandbox}{reason_part}; title is not confirmed in SharedUnlockMethods — reload achievements or use EventBased unlock]",
                                    UnlockError::Http(412, final_412_msg)
                                ));
                            }
                        }
                    } else {
                        debug_log(&format!(
                            "stage=unlock-412-exhausted auth_source={auth_source} sandbox={auth_sandbox}{reason_part} method_confirmed=true title_id={}",
                            req.title_id
                        ));
                        return Err(format!(
                            "{} [auth={auth_source}, sandbox={auth_sandbox}{reason_part}]",
                            UnlockError::Http(412, final_412_msg)
                        ));
                    }
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        UnlockMethod::EventBased => {
            let bodies: Vec<V> = if !req.event_payloads.is_empty() {
                req.event_payloads.clone()
            } else {
                vec![json!({
                    "name": "AchievementUnlock",
                    "data": {
                        "titleId": req.title_id.to_string(),
                        "serviceConfigId": req.scid,
                        "achievementId": req.achievement_id,
                        "xuid": s.uid
                    }
                })]
            };
            send_event_bodies(bodies)?;
            true
        }
    };

    let verification = verify_achievement_unlock_with(read_progress, stop, delay)?;
    let message = if verification.confirmed {
        format!(
            "Verified unlocked: {} ({} checks).",
            req.achievement_name, verification.reads
        )
    } else {
        format!(
            "Submitted, not yet confirmed ({}) · use Retry to try again.",
            verification.progress
        )
    };
    Ok(UnlockOutcome {
        key: key.to_owned(),
        title_id: req.title_id.to_string(),
        achievement_id: req.achievement_id.clone(),
        achievement_name: req.achievement_name.clone(),
        submitted,
        confirmed: verification.confirmed,
        progress: verification.progress,
        reads: verification.reads,
        event_token: fresh_token,
        event_fallback_used,
        message,
    })
}

pub fn unlock_achievement(
    s: &Session,
    req: &UnlockRequest,
    key: &str,
    cached_event_token: Option<Arc<Xbl3Credential>>,
    saved_login: Option<(&str, &str)>,
    catalog_root: &std::path::Path,
    events_dir: Option<&str>,
    stop: &Stop,
) -> R<UnlockOutcome> {
    let mut prepared = req.clone();
    if prepared.method == UnlockMethod::EventBased && prepared.event_payloads.is_empty() {
        prepared.event_payloads = crate::catalogue::build_event_achievement_payloads(
            catalog_root,
            events_dir,
            &prepared.title_id.to_string(),
            &prepared.achievement_id,
            &s.uid,
            stop,
        )?;
    }
    let session_auth = s.auth_header();
    let title_auth_override = if prepared.method == UnlockMethod::TitleManaged && !s.sisu_authorized
    {
        match acquire_sandbox_unlock_auth(s, saved_login, Some(session_auth.as_str()), stop) {
            Ok(auth) => Some(auth),
            Err(e) => {
                debug_log(&format!(
                    "stage=unlock-proactive-sandbox-auth-failed title_id={} err={e}",
                    prepared.title_id
                ));
                None
            }
        }
    } else {
        None
    };
    let c = client()?;
    let title_id = prepared.title_id;
    let legacy_360 = prepared.legacy_360;
    let achievement_id = prepared.achievement_id.clone();
    let title_id_str = title_id.to_string();
    unlock_achievement_with(
        &c,
        s,
        &prepared,
        key,
        cached_event_token,
        title_auth_override,
        |exclude, stop| acquire_sandbox_unlock_auth(s, saved_login, exclude, stop),
        |stop| {
            crate::catalogue::build_event_achievement_payloads(
                catalog_root,
                events_dir,
                &title_id_str,
                &achievement_id,
                &s.uid,
                stop,
            )
        },
        |stop| acquire_event_token(s, saved_login, stop),
        |stop| {
            let rows = achievements_for_title(s, title_id, legacy_360, stop)?;
            Ok(rows
                .awards
                .iter()
                .zip(rows.facts.iter())
                .find(|(a, _)| a.id == achievement_id)
                .map(|(_, f)| AchievementProgressSnapshot {
                    state: if f.2 == "Earned" {
                        "Achieved".to_owned()
                    } else {
                        f.2.clone()
                    },
                    progress: f.2.clone(),
                }))
        },
        sleep_cancellable,
        stop,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    const ID: &str = "11223344-2233-4455-6677-8899aabbccdd";
    struct Fake {
        replies: RefCell<Vec<V>>,
        urls: RefCell<Vec<String>>,
    }
    impl Fake {
        fn new(mut r: Vec<V>) -> Self {
            r.reverse();
            Self {
                replies: RefCell::new(r),
                urls: RefCell::new(vec![]),
            }
        }
        fn next(&self, url: &str) -> R<V> {
            self.urls.borrow_mut().push(url.to_owned());
            self.replies.borrow_mut().pop().ok_or("No fixture".into())
        }
    }
    impl Wire for Fake {
        fn form(&self, url: &str, fields: &[(&str, &str)]) -> R<V> {
            assert_eq!(url, TOKEN);
            if fields.contains(&("grant_type", "refresh_token")) {
                assert!(fields.contains(&("refresh_token", "fixture-refresh")));
                assert!(fields.contains(&("client_id", ID)));
                assert!(fields.contains(&("scope", KEEP_SCOPE)));
            } else {
                assert!(fields.contains(&("code_verifier", "fixture")));
            }
            assert!(!fields.iter().any(|(k, _)| *k == "client_secret"));
            self.next(url)
        }
        fn post(&self, url: &str, v: V) -> R<V> {
            if url == XUSER {
                assert_eq!(v["Properties"]["RpsTicket"], "d=example")
            } else {
                assert_eq!(url, XSTS);
                assert_eq!(v["Properties"]["UserTokens"][0], "test-user")
            }
            self.next(url)
        }
        fn get(&self, auth: &str, url: &str, version: &str) -> R<V> {
            assert_eq!(auth, "XBL3.0 x=sample;test-xsts");
            if url.contains("/titleachievements") {
                assert_eq!(version, "3");
            } else if url.contains("/achievements") {
                assert!(version == "4" || version == "2", "unexpected contract {version}");
            } else {
                assert_eq!(version, "2");
            }
            self.next(url)
        }
    }
    fn samples() -> Vec<V> {
        vec![
            json!({"access_token":"example"}),
            json!({"Token":"test-user"}),
            json!({"Token":"test-xsts","DisplayClaims":{"xui":[{"uhs":"sample","xid":"1234"}]}}),
            json!({"profileUsers":[{"id":"1234","settings":[{"id":"Gamertag","value":"Fixture"},{"id":"Gamerscore","value":"450"}]}]}),
        ]
    }
    pub(super) fn logged() -> Session {
        exchange(
            &Fake::new(samples()),
            ID,
            "test",
            "fixture",
            &Stop::default(),
            CALLBACK,
        )
        .unwrap()
        .0
    }
    #[test]
    fn account_picture_is_optional_in_the_verified_profile() {
        assert!(logged().picture.is_empty());
        assert!(PROFILE.contains("Gamertag,GameDisplayPicRaw,Gamerscore"));
        let mut fixture=samples();
        let url="https://images-eds-ssl.xboxlive.com/image?url=fixture";
        fixture[3]["profileUsers"][0]["settings"].as_array_mut().unwrap()
            .push(json!({"id":"GameDisplayPicRaw","value":url}));
        let session=exchange(&Fake::new(fixture),ID,"test","fixture",&Stop::default(),CALLBACK).unwrap().0;
        assert_eq!(session.picture,url);
        assert_eq!(session.gamertag,"Fixture");
        assert_eq!(session.score,"450");
    }
    #[test]
    fn long_gamerpic_survives_verified_sign_in() {
        let url = format!("https://images-eds-ssl.xboxlive.com/image?url={}+%2B%3D&format=png", "a9_A-".repeat(90));
        let mut fixture = samples();
        fixture[3]["profileUsers"][0]["settings"].as_array_mut().unwrap()
            .push(json!({"id":"GameDisplayPicRaw","value":url}));
        let session = exchange(&Fake::new(fixture), ID, "test", "fixture", &Stop::default(), CALLBACK).unwrap().0;
        assert_eq!(session.picture.len(), url.len());
        assert_eq!(session.picture, url);
    }
    #[test]
    fn refreshed_gamerpic_preserves_opaque_url_and_checks_identity() {
        let url = format!("https://images-eds-ssl.xboxlive.com/image?url={}+%2B%3D", "a9_A-".repeat(150));
        let mut me = samples().pop().unwrap();
        let settings = me["profileUsers"][0]["settings"].as_array_mut().unwrap();
        settings.push(json!({"id":"GameDisplayPicRaw","value":""}));
        settings.push(json!({"id":"GameDisplayPicRaw","value":url}));
        assert!(refreshed_profile(&me, "4321").is_err());
        assert_eq!(refreshed_profile(&me, "1234").unwrap(), ("Fixture".into(), "450".into(), url));
    }
    #[test]
    fn picture_link_never_truncates_or_sanitizes_invalid_input() {
        let prefix = "https://images-eds-ssl.xboxlive.com/image?url=";
        let max = format!("{prefix}{}", "x".repeat(crate::gamerpic::MAX_URL - prefix.len()));
        let read = |value: &str| profile_picture(&json!({"settings":[{"id":"GameDisplayPicRaw","value":value}]}));
        assert_eq!(read(&max), max);
        assert_eq!(read(&format!("{max}x")), "");
        assert_eq!(read(&format!("{prefix}abc\ndef")), "");
        assert_eq!(scalar(&json!("x".repeat(400))).len(), 200);
    }
    fn xbl3_cred() -> Xbl3Credential {
        Xbl3Credential {
            uhs: "UHS123".into(),
            token: "SECRET-TOKEN".into(),
            not_after: SystemTime::now() + Duration::from_secs(2 * 3600),
        }
    }
    #[test]
    fn xbl3_header_value_formats() {
        assert_eq!(xbl3_cred().header_value(), "XBL3.0 x=UHS123;SECRET-TOKEN");
    }
    #[test]
    fn xbl3_is_usable_respects_skew() {
        let c = xbl3_cred();
        assert!(c.is_usable(Duration::from_secs(2 * 60)));
        assert!(!c.is_usable(Duration::from_secs(3 * 3600)));
    }
    #[test]
    fn xbl3_debug_redacts_token() {
        let rendered = format!("{:?}", xbl3_cred());
        assert!(rendered.contains("<redacted>"));
        assert!(!rendered.contains("SECRET-TOKEN"));
    }
    #[test]
    fn rps_ticket_prefix_and_not_after_parsing() {
        struct ExpectTicket {
            expected: &'static str,
            replies: RefCell<Vec<V>>,
        }
        impl Wire for ExpectTicket {
            fn form(&self, _url: &str, _fields: &[(&str, &str)]) -> R<V> {
                unreachable!("unexpected form request")
            }
            fn post(&self, url: &str, v: V) -> R<V> {
                if url == XUSER {
                    assert_eq!(v["Properties"]["RpsTicket"], self.expected);
                }
                self.replies.borrow_mut().pop().ok_or("No fixture".into())
            }
            fn get(&self, auth: &str, _url: &str, _version: &str) -> R<V> {
                assert_eq!(auth, "XBL3.0 x=sample;test-xsts");
                self.replies.borrow_mut().pop().ok_or("No fixture".into())
            }
        }
        let make_replies = |not_after: &str| {
            let mut r = vec![
                json!({"Token":"test-user"}),
                json!({"Token":"test-xsts","NotAfter":not_after,"DisplayClaims":{"xui":[{"uhs":"sample","xid":"1234"}]}}),
                json!({"profileUsers":[{"id":"1234","settings":[{"id":"Gamertag","value":"Fixture"},{"id":"Gamerscore","value":"450"}]}]}),
            ];
            r.reverse();
            r
        };
        let s = xbox_profile(
            &ExpectTicket {
                expected: "t=compact-token",
                replies: RefCell::new(make_replies("2099-01-01T00:00:00.5Z")),
            },
            Secret::new("compact-token".into()),
            "t",
            &Stop::default(),
        )
        .unwrap();
        assert!(!s.expired());
        // Already-prefixed WAM tickets must not become "t=t=...".
        let s_prefixed = xbox_profile(
            &ExpectTicket {
                expected: "t=compact-token",
                replies: RefCell::new(make_replies("2020-01-01T00:00:00Z")),
            },
            Secret::new("t=compact-token".into()),
            "t",
            &Stop::default(),
        )
        .unwrap();
        assert!(s_prefixed.expired());
        assert_eq!(
            parse_rfc3339_utc("1970-01-01T00:00:00Z"),
            Some(SystemTime::UNIX_EPOCH)
        );
        assert!(parse_rfc3339_utc("2025-02-29T00:00:00Z").is_none());
        assert!(parse_rfc3339_utc("2024-02-29T00:00:00Z").is_some());
        assert!(is_xbox_app_client("000000004424DA1F"));
        assert!(!is_xbox_app_client(ID));
    }
    #[test]
    fn sign_in_and_mismatch() {
        let session = logged();
        assert_eq!(session.gamertag, "Fixture");
        assert_eq!(session.score, "450");
        let mut bad = samples();
        bad[3]["profileUsers"][0]["id"] = json!("987");
        assert!(exchange(
            &Fake::new(bad),
            ID,
            "test",
            "fixture",
            &Stop::default(),
            CALLBACK
        )
        .is_err());
        assert!(exchange(
            &Fake::new(vec![json!({"error":"denied"})]),
            ID,
            "test",
            "fixture",
            &Stop::default(),
            CALLBACK
        )
        .is_err())
    }
    #[test]
    fn browser_resume_after_database_reopen_rotates_and_signout_wins() {
        use crate::data::Db;
        let dir = std::env::temp_dir().join(format!("al-login-{}", random()));
        std::fs::create_dir(&dir).unwrap();
        let saved = {
            let db = Db::open(Some(&dir)).unwrap();
            let mut input = samples();
            input[0]["refresh_token"] = json!("fixture-refresh");
            let (s, method) = exchange(
                &Fake::new(input),
                ID,
                "test",
                "fixture",
                &Stop::default(),
                CALLBACK,
            )
            .unwrap();
            let blob = verified(ID, s, method, true, String::new(), None, true)
                .unwrap()
                .protected
                .unwrap();
            remember::replace(&db, "", &blob).unwrap();
            assert!(!crate::records::bundle(&db, None)
                .unwrap()
                .to_string()
                .contains(&blob));
            assert!(!blob.contains("fixture-refresh"));
            blob
        };
        let db = Db::open(Some(&dir)).unwrap();
        let mut rotated = samples();
        rotated[0]["refresh_token"] = json!("renewed-fixture");
        let login = restore(
            &Fake::new(rotated),
            ID,
            remember::current(&db),
            &Stop::default(),
            |_| panic!("unexpected broker request"),
        )
        .unwrap();
        assert_eq!(login.previous, saved);
        assert_eq!(login.session.gamertag, "Fixture");
        let replacement = login.protected.unwrap();
        remember::replace(&db, &saved, &replacement).unwrap();
        let value = remember::open(&remember::current(&db), ID).unwrap();
        assert!(matches!(&value.method, Method::Browser(v) if v=="renewed-fixture"));
        remember::clear(&db).unwrap();
        assert!(remember::replace(&db, &replacement, &saved).is_err());
        assert!(remember::current(&db).is_empty());
        drop(db);
        std::fs::remove_file(dir.join("desk.sqlite")).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
    #[test]
    fn broker_resume_is_bound_to_registration_and_xbox_profile() {
        let mut saved = Saved {
            app: ID.to_owned(),
            user: "1234".into(),
            method: Method::Windows("test-account".into()),
        };
        let blob = remember::seal(&saved).unwrap();
        let wire = Fake::new(samples().into_iter().skip(1).collect());
        let recovered = restore(&wire, ID, blob.clone(), &Stop::default(), |account| {
            assert_eq!(account, "test-account");
            Ok(Secret::new("example".into()))
        })
        .unwrap();
        assert_eq!(recovered.session.uid, "1234");
        assert_eq!(wire.urls.borrow().len(), 3);
        assert!(restore(
            &wire,
            "11223344-2233-4455-6677-8899aabbccee",
            blob.clone(),
            &Stop::default(),
            |_| panic!("wrong client")
        )
        .is_err());
        assert!(restore(
            &wire,
            ID,
            format!("AA{blob}"),
            &Stop::default(),
            |_| panic!("corrupt cache")
        )
        .is_err());
        assert!(restore(
            &wire,
            ID,
            blob.clone(),
            &Arc::new(AtomicBool::new(true)),
            |_| panic!("cancelled")
        )
        .is_err());
        assert!(restore(&wire, ID, blob, &Stop::default(), |_| Err(
            "interaction required".into()
        ))
        .is_err());
        assert_eq!(wire.urls.borrow().len(), 3);
        saved.user = "9876".into();
        let other = Fake::new(samples().into_iter().skip(1).collect());
        let result = restore(
            &other,
            ID,
            remember::seal(&saved).unwrap(),
            &Stop::default(),
            |_| Ok(Secret::new("example".into())),
        );
        assert!(matches!(result,Err(e) if e.contains("Xbox account changed")));
    }
    #[test]
    fn browser_silent_sign_in_does_not_open_a_browser_on_denial() {
        let saved = Saved {
            app: ID.to_owned(),
            user: "1234".into(),
            method: Method::Browser("fixture-refresh".into()),
        };
        let blob = remember::seal(&saved).unwrap();
        let wire = Fake::new(vec![json!({"error":"invalid_grant"})]);
        assert!(
            restore(&wire, ID, blob.clone(), &Stop::default(), |_| panic!(
                "unexpected broker request"
            ))
            .is_err()
        );
        assert_eq!(wire.urls.borrow().as_slice(), [TOKEN]);
        let login = restore(&Fake::new(samples()), ID, blob, &Stop::default(), |_| {
            panic!("unexpected broker request")
        })
        .unwrap();
        let recovered = remember::open(&login.protected.unwrap(), ID).unwrap();
        assert!(matches!(&recovered.method,Method::Browser(s) if s=="fixture-refresh"));
    }
    #[test]
    fn pkce_and_callback_guards() {
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        assert!(login_url("", "s", "v", CALLBACK, false).is_err());
        let url = login_url(ID, "s", "v", CALLBACK, false).unwrap();
        assert_eq!(url.host_str(), Some("login.microsoftonline.com"));
        assert!(!url.as_str().contains("offline_access"));
        let automatic = login_url(ID, "s", "v", CALLBACK, true).unwrap();
        assert!(automatic
            .query_pairs()
            .any(|(k, v)| k == "scope" && v == KEEP_SCOPE));
        let req = |p: &str| format!("GET /callback?{p} HTTP/1.1\r\nHost: localhost\r\n\r\n");
        for query in [
            "code=x",
            "state=a&code=x",
            "state=s&state=a&code=x",
            "state=s&code=x&code=y",
        ] {
            assert!(callback(&req(query), "s", "localhost").is_none())
        }
        assert!(callback(&req("state=s&code=x"), "s", "wrong").is_none());
        assert!(
            callback(&req("state=s&error=access_denied"), "s", "localhost")
                .unwrap()
                .is_err()
        );
    }
    #[test]
    fn loopback_returns_only_to_same_attempt() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let sender = thread::spawn(move || {
            for (state, status) in [("prior", "400"), ("valid", "200")] {
                let mut s = std::net::TcpStream::connect(addr).unwrap();
                write!(s,"GET /callback?code=local%20test&state={state} HTTP/1.1\r\nHost: {addr}\r\n\r\n").unwrap();
                let mut reply = String::new();
                s.read_to_string(&mut reply).unwrap();
                assert!(reply.starts_with(&format!("HTTP/1.1 {status}")));
                assert!(!reply.contains("local%20test"));
            }
        });
        let code = receive(
            listener,
            "valid",
            &Stop::default(),
            Duration::from_secs(5),
            true,
        )
        .unwrap();
        sender.join().unwrap();
        assert_eq!(&*code, "local test");
    }
    #[test]
    fn repair_history_fallback_uses_paged_titles_only_for_incompatible_queries() {
        struct WireStatus(u16, Fake);
        impl Wire for WireStatus {
            fn get(&self, auth:&str, url:&str, version:&str) -> R<V> {
                if url.contains("titlehub.") {
                    assert!(url.ends_with("/decoration/Achievement?maxItems=10000"));
                    return Err(format!("Xbox read ({}). Test",self.0));
                }
                self.1.get(auth,url,version)
            }
            fn form(&self,_:&str,_:&[(&str,&str)]) -> R<V> {unreachable!()}
            fn post(&self,_:&str,_:V) -> R<V> {unreachable!()}
        }
        let w=WireStatus(400,Fake::new(vec![json!({"titles":[{"titleId":42,"name":"Example","earnedAchievements":3,"currentGamerscore":60}]})]));
        let h=fetch_history(&w,&logged(),&Stop::default()).unwrap();
        assert!(h.progress_only);
        assert_eq!((h.titles[0].completed,h.titles[0].score),(3,60));
        assert!(w.1.urls.borrow()[0].contains("/history/titles?maxItems=200"));
        for code in [401,403,429,500] {
            let w=WireStatus(code,Fake::new(vec![]));
            assert!(fetch_history(&w,&logged(),&Stop::default()).is_err());
            assert!(w.1.urls.borrow().is_empty());
        }
    }
    #[test]
    fn read_achievement_details_preserves_dates_rarity_partial_progress_and_secrets() {
        let result=parse_achievements(2,vec![
          json!({"titleId":2,"id":"1","name":"First","progressState":"Achieved","gamerscore":5,
                 "rarity":{"currentPercentage":2.53,"currentCategory":"Rare"},"progression":{"timeUnlocked":"2026-01-31T12:23:00Z"},
                 "mediaAssets":[{"type":"Icon","url":"https://images-eds-ssl.xboxlive.com/item"}]}),
          json!({"titleId":2,"id":"2","name":"Next","isSecret":true,"description":"spoiler","progressState":"InProgress",
                 "progression":{"requirements":[{"current":2,"target":5}]},"imageUrl":"spoiler"})
        ]).unwrap();
        assert_eq!(result.awards.len(),result.facts.len());
        assert!(result.awards[0].caption.contains("2026-01-31"));
        assert!(result.awards[0].caption.contains("2.53%"));
        assert_eq!(result.awards[0].reward,"5 G");
        assert!(result.awards[0].image.is_some());
        assert!(result.awards[1].image.is_none());
        assert_eq!(result.awards[1].percent,Some(40));
        assert!(!result.facts[1].1.contains("spoiler"));
    }
    #[test]
    fn profile_lookups_use_only_the_requested_visible_profile(){
        let w=Fake::new(vec![json!({"profileUsers":[{"id":"987654"}]}), json!({"titles":[
            {"titleId":"2030093255","name":"Fixture game","devices":["XboxOne"],"achievement":{"currentAchievements":2,"totalAchievements":5,"currentGamerscore":40}}
        ]})]);
        let s=logged();
        let games=player_games(&w,&s,"Sample Player#42",&Stop::default()).unwrap();
        assert_eq!(games[0].name,"Fixture game");
        let urls=w.urls.borrow();
        assert_eq!(urls.len(),2);
        assert!(urls[0].contains("Sample%20Player%2342"));
        assert!(urls[1].contains("/xuid(987654)/"));
        let w=Fake::new(vec![json!({"profileUsers":[]})]);
        assert!(player_games(&w,&s,"../bad",&Stop::default()).is_err());
        assert!(w.urls.borrow().is_empty());
        assert!(player_games(&w,&s,"Unavailable",&Stop::default()).is_err());
        assert_eq!(w.urls.borrow().len(),1);
    }
    #[test]
    fn titlehub_history_matches_csharp_schema() {
        let w = Fake::new(vec![json!({
            "achievementSummary": {"mythicsUnlocked": 7},
            "titles": [
                {
                    "titleId": "2030093255",
                    "name": "Forza Horizon 5",
                    "devices": ["XboxSeries", "PC"],
                    "displayImage": "https://store-images.s-microsoft.com/image/fh5.jpg",
                    "serviceConfigId": ID,
                    "titleHistory": {"lastTimePlayed": "2026-12-20T12:00:00Z"},
                    "achievement": {
                        "currentAchievements": 100,
                        "totalAchievements": 164,
                        "currentGamerscore": 1800,
                        "isMythic": true
                    }
                },
                {
                    "titleId": "1234567890",
                    "name": "Legacy 360",
                    "devices": ["Xbox360"],
                    "achievement": {
                        "currentAchievements": 10,
                        "totalAchievements": 10,
                        "currentGamerscore": 200,
                        "baseGameCount": 10,
                        "baseGameCompleted": 10
                    }
                }
            ]
        })]);
        let h = fetch_history(&w, &logged(), &Stop::default()).unwrap();
        assert_eq!(h.account_mythics, Some(7));
        assert_eq!(h.titles.len(), 2);
        assert_eq!(h.titles[0].completed, 100);
        assert_eq!(h.titles[0].total, 164);
        assert_eq!(h.titles[0].score, 1800);
        assert!(h.titles[0].progress_known);
        assert_eq!(h.titles[0].mythic, Some(true));
        assert_eq!(h.titles[0].last_played.as_deref(), Some("2026-12-20T12:00:00Z"));
        assert_eq!(h.configs["2030093255"], ID);
        assert_eq!(h.titles[1].mythic, Some(true));
        assert!(w.urls.borrow()[0].starts_with(
            "https://titlehub.xboxlive.com/users/xuid(1234)/titles/titleHistory/decoration/"
        ));
        assert!(w.urls.borrow()[0].contains("maxItems=10000"));
    }
    #[test]
    fn achievements_360_challenge_filter_and_null_state() {
        let rows = parse_achievements(
            42,
            vec![
                json!({"id":"1","name":"Timed Challenge","titleId":42,"achievementType":"Challenge","progressState":"Achieved","rewards":[{"type":"Gamerscore","value":"0"}]}),
                json!({"id":"2","name":"360 Unlocked","titleId":42,"unlocked":true,"gamerscore":50,"description":"Done"}),
                json!({"id":"3","name":"360 Locked","titleId":42,"unlocked":false,"gamerscore":25,"description":"Nope"}),
                json!({"id":"4","name":"Unknown State","titleId":42,"progressState":"Null","gamerscore":10}),
            ],
        )
        .unwrap();
        assert_eq!(rows.facts.len(), 3);
        assert_eq!(rows.totals, Some((1, 3, 50)));
        assert_eq!(rows.facts[0].2, "Earned");
        assert_eq!(rows.facts[1].2, "Locked");
        assert_eq!(rows.facts[2].2, "Unverified");
        // Ensure legacy 360 scan hits titleachievements with contract v3.
        let w = Fake::new(vec![json!({
            "achievements": [{"id":"2","name":"360 Unlocked","titleId":42,"unlocked":true,"gamerscore":50,"description":"Done"}]
        })]);
        let scan = scan_with_modes(&w, &logged(), &[(42, true)], &Stop::default()).unwrap();
        assert_eq!(scan.rows.len(), 1);
        assert!(w.urls.borrow()[0].contains("/titleachievements?maxItems=1000&titleId=42"));
    }
    #[test]
    fn scoped_paging() {
        let w = Fake::new(vec![
            json!({"titles":[{"titleId":1,"name":"A","currentGamerscore":400,"earnedAchievements":6}],"pagingInfo":{"continuationToken":"next&x=3"}}),
            json!({"titles":[{"titleId":2,"name":"B","platform":"PC","serviceConfigId":ID}]}),
        ]);
        let rows = pages(
            &w,
            &logged(),
            "history/titles",
            "titles",
            None,
            &Stop::default(),
        )
        .unwrap();
        let h = convert_history(rows).unwrap();
        assert_eq!(h.titles.len(), 2);
        assert_eq!(h.titles[0].score, 400);
        assert_eq!(h.configs["2"], ID);
        assert!(w.urls.borrow()[1].contains("next%26x%3D3"));
        assert!(w.urls.borrow()[0].contains("xuid(1234)"));
    }
    #[test]
    fn cancellation_and_repeated_pages() {
        let a = json!({"titles":[],"pagingInfo":{"continuationToken":"same"}});
        let w = Fake::new(vec![a.clone(), a]);
        assert!(pages(
            &w,
            &logged(),
            "history/titles",
            "titles",
            None,
            &Arc::new(AtomicBool::new(true))
        )
        .is_err());
        assert!(w.urls.borrow().is_empty());
        assert!(pages(
            &w,
            &logged(),
            "history/titles",
            "titles",
            None,
            &Stop::default()
        )
        .is_err());
    }
    #[test]
    fn achievement_and_stats() {
        let earned = json!({"id":"1","name":"First","titleId":2,"progressState":"Achieved","rewards":[{"type":"Gamerscore","value":"25"}]});
        assert!(parse_achievements(1, vec![earned.clone()]).is_err());
        let r=parse_achievements(2,vec![earned.clone(),earned,json!({"name":"Second","id":"2","titleId":2,"progressState":"InProgress","progression":{"requirements":[{"current":"9","target":"10"}]}})]).unwrap();
        assert_eq!(r.totals, Some((1, 2, 25)));
        assert_eq!(r.facts[1].2, "9 / 10");
        assert_eq!(
            parse_stats(json!({"user":{"stats":[{"statname":"Wins","value":35}]}})).unwrap()[0].2,
            "35"
        );
        assert!(stats(&logged(), 2, ID, "/unexpected", &Stop::default()).is_err());
    }
    #[test]
    fn authentication_is_not_replayed_to_another_host() {
        let malformed = Fake::new(vec![json!({"unexpected":[]})]);
        assert!(pages(
            &malformed,
            &logged(),
            "history/titles",
            "titles",
            None,
            &Stop::default()
        )
        .is_err());
        assert_eq!(malformed.urls.borrow().len(), 1);
        assert!(malformed.urls.borrow()[0]
            .starts_with("https://achievements.xboxlive.com/users/xuid(1234)/history/titles?"));
        assert!(parse_achievements(2, vec![json!({"id":1})]).is_err());
    }
    #[test]
    fn localhost_registration_and_one_time_callback() {
        assert!(check_local(ID, false).is_ok());
        assert!(check_local("not-a-guid", false).is_err());
        let (l, uri) = listen(false).unwrap();
        let addr = l.local_addr().unwrap();
        assert!(addr.ip().is_loopback());
        assert_eq!(uri, format!("http://localhost:{}", addr.port()));
        let target = login_url(ID, "xyz", "verify", &uri, false).unwrap();
        assert!(target
            .query_pairs()
            .any(|(k, v)| k == "redirect_uri" && v == uri));
        let sender = thread::spawn(move || {
            for (host, path, expected) in [
                ("example.org", "/", "400"),
                ("localhost", "/callback", "400"),
                ("localhost", "/", "200"),
            ] {
                let mut stream = std::net::TcpStream::connect(addr).unwrap();
                write!(
                    stream,
                    "GET {path}?code=example&state=xyz HTTP/1.1\r\nHost: {host}:{}\r\n\r\n",
                    addr.port()
                )
                .unwrap();
                let mut buf = String::new();
                stream.read_to_string(&mut buf).unwrap();
                assert!(buf.starts_with(&format!("HTTP/1.1 {expected}")));
            }
        });
        let value = receive(l, "xyz", &Stop::default(), Duration::from_secs(5), false).unwrap();
        sender.join().unwrap();
        assert_eq!(value.as_str(), "example");
        assert!(std::net::TcpStream::connect(addr).is_err());
        assert!(auth_error("invalid_scope").contains("XboxLive.signin"));
        assert!(!auth_error("unknown-personal-info").contains("personal-info"));
    }
    #[test]
    fn presence_validates_profile_and_foreground() {
        let mut v = json!({"xuid":"1234","state":"Online","devices":[{"type":"PC","titles":[
        {"id":"100","name":"Other","state":"active","placement":"background"},
        {"id":101,"name":"Fixture","state":"Active","placement":"Full"},
        {"id":"102","name":"Previous","state":"inactive"}]}]});
        assert!(parse_presence(v.clone(), "4321").is_err());
        let p = parse_presence(v.clone(), "1234").unwrap();
        assert_eq!(p.current.as_deref(), Some("101"));
        assert!(p.description.contains("Fixture"));
        v["state"] = json!("Offline");
        assert!(parse_presence(v, "1234").unwrap().current.is_none());
    }
    #[test]
    fn repair_history_uses_partial_and_flat_data_without_inventing_zeros() {
        let h=convert_history(vec![
            json!({"titleId":"42","name":"First","achievement":{}}),
            json!({"titleId":42,"name":"First","earnedAchievements":8,"totalAchievements":15}),
            json!({"titleId":43,"name":"Second","achievement":{"currentAchievements":0,"totalAchievements":40}}),
            json!({"titleId":44,"name":"Third","achievement":{"currentAchievements":0,"totalAchievements":0}}),
            json!({"titleId":45,"name":"Fourth","achievement":{"totalAchievements":22}}),
            json!({"titleId":46,"name":"Fifth","achievement":{},"earnedAchievements":"6","totalAchievements":20}),
        ]).unwrap();
        let visible: Vec<String> = h.titles.iter().map(crate::progress::count_text).collect();
        assert_eq!(visible, ["8 / 15", "0 / 40", "—", "— / 22", "6 / 20"]);
        assert_eq!(h.titles[2].percent(), -1);
        assert_eq!(h.titles[1].percent(), 0);
        assert!(!h.titles[3].progress_known);
    }

    #[test]
    fn missing_details_dont_imply_locked() {
        let r = parse_achievements(
            1,
            vec![
                json!({"id":"1","name":"A","titleId":1}),
                json!({"id":"2","name":"B","titleId":1,"unlocked":false}),
                json!({"id":"3","name":"C","titleId":1,"progressState":"Achieved"}),
            ],
        )
        .unwrap();
        assert_eq!(r.facts[0].2, "Unverified");
        assert_eq!(r.facts[1].2, "Locked");
        assert_eq!(r.facts[2].2, "Earned");
    }

    #[test]
    fn empty_first_title_is_reported_for_next_scan_and_never_turned_into_zero() {
        let f = Fake::new(vec![json!({"achievements":[]})]);
        let scan = scan_with(&f, &logged(), &[25, 26], &Stop::default()).unwrap();
        assert!(scan.rows.is_empty());
        assert_eq!(scan.empty_title.as_deref(), Some("25"));
        assert!(scan.issue.is_some());
        assert_eq!(f.urls.borrow().len(), 1);
    }

    #[test]
    fn check_missing_short_batch() {
        let f = Fake::new(vec![
            json!({"achievements":[{"name":"Sample","id":"1","titleId":1,"progressState":"Achieved"}]}),
            json!({"achievements":[]}),
        ]);
        let s = logged();
        assert!(scan_with(&f, &s, &[1, 2, 3, 4, 5, 6], &Stop::default()).is_err());
        let stop = Stop::default();
        stop.store(true, Ordering::Release);
        assert!(scan_with(&f, &s, &[1], &stop).is_err());
        assert!(f.urls.borrow().is_empty());
        let result = scan_with(&f, &s, &[1, 2, 3], &Stop::default()).unwrap();
        assert_eq!(result.rows.len(), 1);
        assert!(result.issue.is_some());
        assert_eq!(f.urls.borrow().len(), 2);
    }
    #[test]
    fn store_boundary() {
        assert_eq!(
            product_id(
                "https://www.xbox.com/en-us/games/store/halo-infinite/9PP5G1F0C2B6?ignored=yes"
            )
            .unwrap(),
            "9PP5G1F0C2B6"
        );
        assert!(product_id("https://example.com/9PP5G1F0C2B6").is_err());
        assert!(product_id("abc").is_err())
    }
    #[test]
    fn event_token_normalization_validation_user_hash_and_expiry() {
        let future_exp = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 3600;
        let past_exp = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            - 120;
        let make_jwt = |exp: u64| {
            let header = B64.encode(r#"{"alg":"none"}"#);
            let payload = B64.encode(format!(r#"{{"exp":{exp}}}"#));
            format!("{header}.{payload}.sig")
        };
        let raw_tickets = format!(
            "tickets: \"1\"=\"XBL3.0 x=123456789;{}\"",
            make_jwt(future_exp)
        );
        let norm = normalize_event_token(&raw_tickets).unwrap();
        assert!(norm.starts_with("x:XBL3.0 x=123456789;"));
        assert_eq!(event_token_user_hash(&norm).as_deref(), Some("123456789"));
        assert!(!event_token_is_different_user(
            &norm,
            "XBL3.0 x=123456789;other"
        ));
        assert!(event_token_is_different_user(
            &norm,
            "XBL3.0 x=999999999;other"
        ));
        // Redacted hash '-' is never treated as proof of a different account.
        assert!(!event_token_is_different_user(
            "x:XBL3.0 x=-;tok",
            "XBL3.0 x=123456789;other"
        ));
        let ok = validate_event_token(&raw_tickets);
        assert!(ok.valid);
        assert!(ok.expires_at.is_some());
        let expired = validate_event_token(&format!("x:XBL3.0 x=123456789;{}", make_jwt(past_exp)));
        assert!(!expired.valid);
        assert!(expired.message.contains("expired"));
        // Opaque (non-JWT) token validates with issuer expiry fallback.
        let opaque = "x:XBL3.0 x=123456789;opaque-encrypted-token";
        let opaque_res = validate_event_token(opaque);
        assert!(opaque_res.valid);
        assert!(opaque_res.expires_at.is_none());
        let issuer_exp = SystemTime::now() + Duration::from_secs(1800);
        let cred = parse_event_token_credential(opaque, Some(issuer_exp)).unwrap();
        assert_eq!(cred.event_header_value(), opaque);
        assert_eq!(cred.tickets_header_value(), format!("\"1\"=\"{opaque}\""));
        let meta = EventTokenExpiryMeta::from_credential(&cred).unwrap();
        assert!(meta.expiry_for_token(opaque).is_some());
        assert!(meta.expiry_for_token("x:XBL3.0 x=123456789;other").is_none());
    }

    #[test]
    fn acquire_event_token_and_account_mismatch() {
        let session = logged();
        let ok_wire = Fake::new(vec![json!({
            "Token": "events-xsts-token",
            "NotAfter": "2099-01-01T00:00:00Z",
            "DisplayClaims": {"xui": [{"uhs": "sample", "xid": "1234"}]}
        })]);
        let tok = acquire_event_token_with(&ok_wire, &session, &Stop::default()).unwrap();
        assert_eq!(tok.event_header_value(), "x:XBL3.0 x=sample;events-xsts-token");
        assert!(tok.is_usable(Duration::from_secs(60)));

        let mismatch_wire = Fake::new(vec![json!({
            "Token": "events-xsts-token",
            "NotAfter": "2099-01-01T00:00:00Z",
            "DisplayClaims": {"xui": [{"uhs": "other", "xid": "1234"}]}
        })]);
        assert!(acquire_event_token_with(&mismatch_wire, &session, &Stop::default()).is_err());

        let soon_wire = Fake::new(vec![json!({
            "Token": "events-xsts-token",
            "NotAfter": "2020-01-01T00:00:00Z",
            "DisplayClaims": {"xui": [{"uhs": "sample", "xid": "1234"}]}
        })]);
        assert!(acquire_event_token_with(&soon_wire, &session, &Stop::default()).is_err());
    }

    #[test]
    fn acquire_event_token_from_msa_verifies_profile_and_expiry() {
        let msa_wire = Fake::new(vec![
            json!({"Token": "test-user"}),
            json!({"Token": "test-xsts", "DisplayClaims": {"xui": [{"uhs": "sample", "xid": "1234"}]}}),
            json!({"profileUsers": [{"id": "1234", "settings": [{"id": "Gamertag", "value": "Fixture"}]}]}),
            json!({"Token": "ev-tok", "NotAfter": "2099-01-01T00:00:00Z", "DisplayClaims": {"xui": [{"uhs": "sample", "xid": "1234"}]}}),
        ]);
        let tok = acquire_event_token_from_msa(
            &msa_wire,
            Secret::new("example".into()),
            "d",
            "1234",
            &Stop::default(),
        )
        .unwrap();
        assert_eq!(tok.event_header_value(), "x:XBL3.0 x=sample;ev-tok");
    }

    #[test]
    fn spoof_sanitize_xauth_and_heartbeat_uris() {
        assert_eq!(
            sanitize_xauth("  XBL3.0 x=123456;token.value\r\nExtra"),
            "XBL3.0 x=123456;token.value"
        );
        assert_eq!(sanitize_xauth("x:XBL3.0 x=987;abc"), "XBL3.0 x=987;abc");
        assert_eq!(sanitize_xauth("XBL3.0 x=abc;tok"), "");
        assert_eq!(sanitize_xauth("Bearer token"), "");
        let uris = heartbeat_uris("2533274790395904");
        assert_eq!(
            uris,
            [
                "https://userpresence.xboxlive.com/users/xuid(2533274790395904)/devices/current",
                "https://userpresence.xboxlive.com/users/me/devices/current",
                "https://presence-heartbeat.xboxlive.com/users/xuid(2533274790395904)/devices/current/",
                "https://presence-heartbeat.xboxlive.com/users/me/devices/current/",
            ]
        );
    }

    #[test]
    fn presence_spoof_fallback_and_stop_treats_404_as_clean() {
        struct MockPresence {
            post_codes: RefCell<Vec<u16>>,
            del_codes: RefCell<Vec<u16>>,
            seen_urls: RefCell<Vec<String>>,
        }
        impl PresenceWire for MockPresence {
            fn post_presence(&self, auth: &str, url: &str, body: V) -> R<u16> {
                assert_eq!(auth, "XBL3.0 x=12345;test-xsts");
                assert_eq!(body["titles"][0]["id"], "2030093255");
                assert_eq!(body["titles"][0]["state"], "active");
                assert_eq!(body["titles"][0]["expiration"], 600);
                assert_eq!(body["titles"][0]["sandbox"], "RETAIL");
                assert!(body["titles"][0].get("placement").is_none());
                self.seen_urls.borrow_mut().push(url.to_owned());
                Ok(self.post_codes.borrow_mut().remove(0))
            }
            fn delete_presence(&self, auth: &str, url: &str) -> R<u16> {
                assert_eq!(auth, "XBL3.0 x=12345;test-xsts");
                self.seen_urls.borrow_mut().push(url.to_owned());
                Ok(self.del_codes.borrow_mut().remove(0))
            }
        }
        let session = logged();
        let mock = MockPresence {
            post_codes: RefCell::new(vec![404, 200]),
            del_codes: RefCell::new(vec![404, 200]),
            seen_urls: RefCell::new(vec![]),
        };
        let res = send_presence_heartbeat_with(
            &mock,
            &session,
            2030093255,
            "Forza Horizon 5",
            Some("XBL3.0 x=12345;test-xsts"),
            &Stop::default(),
        )
        .unwrap();
        assert!(res.active);
        assert_eq!(res.status_code, 200);
        assert_eq!(res.auth_source, "pc-paired");
        assert_eq!(
            res.endpoint,
            "https://userpresence.xboxlive.com/users/me/devices/current"
        );
        assert_eq!(mock.seen_urls.borrow().len(), 2);
        // 404 on stop is normal cleanup and must continue clearing subsequent variants until 2xx.
        stop_presence_spoof_with(
            &mock,
            &session,
            Some("XBL3.0 x=12345;test-xsts"),
            &Stop::default(),
        )
        .unwrap();
        assert_eq!(mock.seen_urls.borrow().len(), 4);

        // Retryable 503 recovers cleanly without failing presence.
        let mock_retry = MockPresence {
            post_codes: RefCell::new(vec![503, 503, 503, 503, 200]),
            del_codes: RefCell::new(vec![404, 404, 404, 404]),
            seen_urls: RefCell::new(vec![]),
        };
        let recovered = send_presence_heartbeat_with(
            &mock_retry,
            &session,
            2030093255,
            "Forza Horizon 5",
            Some("XBL3.0 x=12345;test-xsts"),
            &Stop::default(),
        )
        .unwrap();
        assert!(recovered.active);
        assert_eq!(recovered.status_code, 200);
        // All-404 stop still succeeds cleanly.
        stop_presence_spoof_with(
            &mock_retry,
            &session,
            Some("XBL3.0 x=12345;test-xsts"),
            &Stop::default(),
        )
        .unwrap();
        assert_eq!(mock_retry.seen_urls.borrow().len(), 9);
    }

    #[test]
    fn session_does_not_expire_at_one_hour_when_xsts_is_valid_and_triggers_proactive_refresh() {
        let mut s = logged();
        // Simulate a session created > 2 hours ago whose XSTS credential is still valid for 12 hours.
        s.created = Instant::now() - Duration::from_secs(7200);
        s.cred.not_after = SystemTime::now() + Duration::from_secs(12 * 3600);
        assert!(
            !s.expired(),
            "Valid XSTS credentials must not artificially disconnect at 1 hour"
        );
        // Freshly refreshed session does not need proactive refresh yet.
        assert!(!s.needs_refresh(Instant::now()));
        // Session last refreshed >= 45 min ago triggers proactive silent renewal.
        assert!(s.needs_refresh(Instant::now() - Duration::from_secs(46 * 60)));
        // Session within 10 minutes of actual NotAfter triggers proactive silent renewal,
        // while still not expired until within 2 minutes of NotAfter.
        s.cred.not_after = SystemTime::now() + Duration::from_secs(8 * 60);
        assert!(!s.expired());
        assert!(s.needs_refresh(Instant::now()));
        // Within 2 minutes of NotAfter counts as expired.
        s.cred.not_after = SystemTime::now() + Duration::from_secs(60);
        assert!(s.expired());
    }

    #[test]
    fn event_unlock_recovery_retries_once_on_token_failure() {
        let attempts = RefCell::new(0);
        let refreshes = RefCell::new(0);
        let ok = run_event_unlock_recovery(
            true,
            || {
                let mut n = attempts.borrow_mut();
                *n += 1;
                if *n == 1 {
                    Err(UnlockError::Unauthorized(401, "expired".into()))
                } else {
                    Ok(true)
                }
            },
            |_| {
                *refreshes.borrow_mut() += 1;
                Ok(true)
            },
            &Stop::default(),
        )
        .unwrap();
        assert!(ok);
        assert_eq!(*attempts.borrow(), 2);
        assert_eq!(*refreshes.borrow(), 1);

        // When refresh fails, achievement is not retried.
        let attempts2 = RefCell::new(0);
        let err = run_event_unlock_recovery(
            true,
            || {
                *attempts2.borrow_mut() += 1;
                Err(UnlockError::MissingEventToken)
            },
            |_| Ok(false),
            &Stop::default(),
        )
        .unwrap_err();
        assert_eq!(*attempts2.borrow(), 1);
        assert!(err.to_string().contains("not retried"));

        // Non-token HTTP 500 error does not trigger refresh.
        let refreshes3 = RefCell::new(0);
        assert!(run_event_unlock_recovery(
            true,
            || Err(UnlockError::Http(500, "boom".into())),
            |_| {
                *refreshes3.borrow_mut() += 1;
                Ok(true)
            },
            &Stop::default(),
        )
        .is_err());
        assert_eq!(*refreshes3.borrow(), 0);
    }

    #[test]
    fn achievement_unlock_verifier_confirms_only_on_achieved() {
        let states = RefCell::new(vec![
            Some(AchievementProgressSnapshot {
                state: "InProgress".into(),
                progress: "99 / 100".into(),
            }),
            Some(AchievementProgressSnapshot {
                state: "Achieved".into(),
                progress: "Earned".into(),
            }),
        ]);
        let verified = verify_achievement_unlock_with(
            |_| Ok(states.borrow_mut().remove(0)),
            &Stop::default(),
            |_, _| Ok(()),
        )
        .unwrap();
        assert!(verified.confirmed);
        assert_eq!(verified.reads, 2);
        assert_eq!(verified.progress, "Earned");

        let unconfirmed = verify_achievement_unlock_with(
            |_| {
                Ok(Some(AchievementProgressSnapshot {
                    state: "InProgress".into(),
                    progress: "100 / 100".into(),
                }))
            },
            &Stop::default(),
            |_, _| Ok(()),
        )
        .unwrap();
        assert!(!unconfirmed.confirmed);
        assert_eq!(unconfirmed.reads, 5);
    }

    #[test]
    fn shared_unlock_methods_parse_export_and_guards() {
        let mut map = HashMap::new();
        map.insert("2030093255".into(), true);
        map.insert("42".into(), false);
        let exported = SharedUnlockMethods::export(&map).unwrap();
        let parsed = SharedUnlockMethods::from_json(&exported).unwrap();
        assert_eq!(parsed.count(), 2);
        assert_eq!(parsed.find("2030093255"), Some(true));
        assert_eq!(parsed.find("42"), Some(false));
        assert_eq!(parsed.find("999"), None);
        assert!(SharedUnlockMethods::parse(r#"{"schemaVersion":2,"methods":{}}"#).is_err());
        assert!(SharedUnlockMethods::parse(r#"{"schemaVersion":1,"methods":{"0":true}}"#).is_err());
        assert!(SharedUnlockMethods::parse(r#"{"schemaVersion":1,"methods":{"01":true}}"#).is_err());
        assert!(
            SharedUnlockMethods::parse(r#"{"schemaVersion":1,"methods":{"42":"yes"}}"#).is_err()
        );
    }

    #[test]
    fn unlock_achievement_title_managed_and_event_based_with_recovery_and_verify() {
        struct MockUnlock {
            fail_first_event: RefCell<bool>,
            puts: RefCell<usize>,
            posts: RefCell<usize>,
        }
        impl UnlockWire for MockUnlock {
            fn put_achievement_progress(
                &self,
                auth: &str,
                url: &str,
                body: V,
            ) -> Result<u16, UnlockError> {
                assert_eq!(auth, "XBL3.0 x=sample;test-xsts");
                assert!(url.contains("/achievements/11223344-2233-4455-6677-8899aabbccdd/update"));
                assert_eq!(body["titleId"], "42");
                assert_eq!(body["achievements"][0]["id"], "7");
                assert_eq!(body["achievements"][0]["percentComplete"], "100");
                *self.puts.borrow_mut() += 1;
                Ok(200)
            }
            fn post_event_unlock(
                &self,
                auth: &str,
                tickets: &str,
                _url: &str,
                body: V,
            ) -> Result<u16, UnlockError> {
                assert_eq!(auth, "XBL3.0 x=sample;test-xsts");
                assert!(tickets.starts_with("\"1\"=\"x:XBL3.0 x=sample;"));
                assert_eq!(body["data"]["achievementId"], "9");
                *self.posts.borrow_mut() += 1;
                if *self.fail_first_event.borrow() {
                    *self.fail_first_event.borrow_mut() = false;
                    return Err(UnlockError::Unauthorized(401, "stale".into()));
                }
                Ok(200)
            }
        }
        let session = logged();
        let mock = MockUnlock {
            fail_first_event: RefCell::new(true),
            puts: RefCell::new(0),
            posts: RefCell::new(0),
        };
        let tm_req = UnlockRequest {
            title_id: 42,
            scid: ID.into(),
            achievement_id: "7".into(),
            achievement_name: "First".into(),
            legacy_360: false,
            method: UnlockMethod::TitleManaged,
            method_confirmed: true,
            event_payloads: vec![],
        };
        let tm_out = unlock_achievement_with(
            &mock,
            &session,
            &tm_req,
            "x/scid/7",
            None,
            None,
            |_, _| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| {
                Ok(Some(AchievementProgressSnapshot {
                    state: "Achieved".into(),
                    progress: "Earned".into(),
                }))
            },
            |_, _| Ok(()),
            &Stop::default(),
        )
        .unwrap();
        assert!(tm_out.confirmed);
        assert_eq!(*mock.puts.borrow(), 1);

        let ev_req = UnlockRequest {
            title_id: 42,
            scid: ID.into(),
            achievement_id: "9".into(),
            achievement_name: "EventOne".into(),
            legacy_360: false,
            method: UnlockMethod::EventBased,
            method_confirmed: true,
            event_payloads: vec![],
        };
        let stale_tok = Arc::new(Xbl3Credential {
            uhs: "sample".into(),
            not_after: SystemTime::now() + Duration::from_secs(600),
            token: "stale-ev".into(),
        });
        let ev_out = unlock_achievement_with(
            &mock,
            &session,
            &ev_req,
            "x/scid/9",
            Some(stale_tok),
            None,
            |_, _| unreachable!(),
            |_| unreachable!(),
            |_| {
                Ok(Xbl3Credential {
                    uhs: "sample".into(),
                    not_after: SystemTime::now() + Duration::from_secs(3600),
                    token: "fresh-ev".into(),
                })
            },
            |_| {
                Ok(Some(AchievementProgressSnapshot {
                    state: "Achieved".into(),
                    progress: "Earned".into(),
                }))
            },
            |_, _| Ok(()),
            &Stop::default(),
        )
        .unwrap();
        assert!(ev_out.confirmed);
        assert_eq!(*mock.posts.borrow(), 2);
        assert_eq!(
            ev_out.event_token.unwrap().event_header_value(),
            "x:XBL3.0 x=sample;fresh-ev"
        );

        // Device-bound event tokens verified for the same XUID legitimately have a different uhs
        // than the user-only session_auth and must not be discarded as a different account.
        struct DeviceUhsWire {
            posts: RefCell<usize>,
        }
        impl UnlockWire for DeviceUhsWire {
            fn put_achievement_progress(&self, _: &str, _: &str, _: V) -> Result<u16, UnlockError> {
                unreachable!()
            }
            fn post_event_unlock(
                &self,
                auth: &str,
                tickets: &str,
                _url: &str,
                _body: V,
            ) -> Result<u16, UnlockError> {
                assert_eq!(auth, "XBL3.0 x=sample;test-xsts");
                assert_eq!(tickets, "\"1\"=\"x:XBL3.0 x=deviceuhs;device-ev\"");
                *self.posts.borrow_mut() += 1;
                Ok(200)
            }
        }
        let dev_wire = DeviceUhsWire {
            posts: RefCell::new(0),
        };
        let dev_tok = Arc::new(Xbl3Credential {
            uhs: "deviceuhs".into(),
            not_after: SystemTime::now() + Duration::from_secs(3600),
            token: "device-ev".into(),
        });
        let dev_out = unlock_achievement_with(
            &dev_wire,
            &session,
            &ev_req,
            "x/scid/9",
            Some(dev_tok),
            None,
            |_, _| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_| {
                Ok(Some(AchievementProgressSnapshot {
                    state: "Achieved".into(),
                    progress: "Earned".into(),
                }))
            },
            |_, _| Ok(()),
            &Stop::default(),
        )
        .unwrap();
        assert!(dev_out.confirmed);
        assert_eq!(*dev_wire.posts.borrow(), 1);
    }

    #[test]
    fn exophase_parsers_extract_player_games_and_sorted_earned() {
        let html = r#"<script>window.__EXO__ = {"playerProfileId": 987654, "env": "xbox"};</script>"#;
        assert_eq!(parse_exophase_player_id(html).as_deref(), Some("987654"));
        let games_json = r#"{"games":[{"master_id":4455,"meta":{"title":"Vampire Survivors","endpoint_awards":"https://api.exophase.com/public/player/987654/game/4455/earned"}}]}"#;
        let games = parse_exophase_games(games_json);
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].0, "4455");
        assert_eq!(games[0].1, "Vampire Survivors");
        let earned_json = r#"{"list":[{"name":"Second","timestamp":1700003600},{"name":"First","timestamp":1700000000},{"name":"NoTime","timestamp":0}]}"#;
        let earned = parse_exophase_earned(earned_json);
        assert_eq!(earned.len(), 3);
        assert_eq!(earned[0].name, "First");
        assert_eq!(earned[1].name, "Second");
        assert_eq!(earned[2].name, "NoTime");
    }

    #[test]
    fn event_collector_helpers_and_uses_events_detection() {
        assert_eq!(
            authxtoken_header("XBL3.0 x=1234567890;abc.def"),
            "XBL3.0 x=-;abc.def"
        );
        assert_eq!(
            authxtoken_header("XBL3.0 x=-;abc.def"),
            "XBL3.0 x=-;abc.def"
        );

        assert!(check_event_collector_body(200, r#"{"acc":1,"rej":0}"#).is_ok());
        let crack = check_event_collector_body(200, r#"{"TokenCrackingFailure":"expired"}"#)
            .unwrap_err();
        assert!(crack.is_token_failure());
        let rej = check_event_collector_body(200, r#"{"acc":0,"rej":1}"#).unwrap_err();
        assert!(!rej.is_token_failure());
        let efi = check_event_collector_body(200, r#"{"efi":{"bad":"all"}}"#).unwrap_err();
        assert!(!efi.is_token_failure());

        let title_managed_item = json!({
            "id": "1",
            "serviceConfigId": ID,
            "name": "TM",
            "description": "Desc",
            "progressState": "NotStarted",
            "progression": { "requirements": [{ "id": "00000000-0000-0000-0000-000000000000" }] }
        });
        let tm_rows = parse_achievements(42, vec![title_managed_item]).unwrap();
        assert!(!tm_rows.uses_events);

        let event_based_item = json!({
            "id": "2",
            "serviceConfigId": ID,
            "name": "EV",
            "description": "Desc",
            "progressState": "NotStarted",
            "progression": { "requirements": [{ "id": "11111111-2222-3333-4444-555555555555" }] }
        });
        let ev_rows = parse_achievements(42, vec![event_based_item]).unwrap();
        assert!(ev_rows.uses_events);
    }

    #[test]
    fn xbox_request_signer_payload_and_cng_signature_verify() {
        let payload = build_xbox_signature_payload(
            133_000_000_000_000_000,
            "https://sisu.xboxlive.com/authorize?foo=bar",
            "",
            "{\"Sandbox\":\"RETAIL\"}",
        )
        .unwrap();
        assert_eq!(&payload[0..4], &1u32.to_be_bytes());
        assert_eq!(payload[4], 0);
        assert_eq!(&payload[5..13], &133_000_000_000_000_000u64.to_be_bytes());
        assert_eq!(payload[13], 0);
        assert_eq!(
            &payload[14..],
            b"POST\0/authorize?foo=bar\0\0{\"Sandbox\":\"RETAIL\"}\0"
        );

        let signer = XboxRequestSigner::new().unwrap();
        let pk = signer.proof_key();
        assert_eq!(pk["use"], "sig");
        assert_eq!(pk["alg"], "ES256");
        assert_eq!(pk["kty"], "EC");
        assert_eq!(pk["crv"], "P-256");
        assert_eq!(B64.decode(pk["x"].as_str().unwrap()).unwrap().len(), 32);
        assert_eq!(B64.decode(pk["y"].as_str().unwrap()).unwrap().len(), 32);

        let sig_hdr = signer
            .sign_request("https://device.auth.xboxlive.com/device/authenticate", "", "{}")
            .unwrap();
        let raw = base64::engine::general_purpose::STANDARD
            .decode(sig_hdr)
            .unwrap();
        assert_eq!(raw.len(), 76);
        assert_eq!(&raw[0..4], &1u32.to_be_bytes());
        let ts = u64::from_be_bytes(raw[4..12].try_into().unwrap());
        let rebuilt = build_xbox_signature_payload(
            ts,
            "https://device.auth.xboxlive.com/device/authenticate",
            "",
            "{}",
        )
        .unwrap();
        assert!(signer.verify_bytes(&rebuilt, &raw[12..]));

        let title_body = build_title_authenticate_body(
            "dev-tok",
            "t=msa-tok",
            &signer.proof_key(),
        );
        assert_eq!(title_body["RelyingParty"], "http://auth.xboxlive.com");
        assert_eq!(title_body["TokenType"], "JWT");
        assert_eq!(title_body["Properties"]["AuthMethod"], "RPS");
        assert_eq!(title_body["Properties"]["DeviceToken"], "dev-tok");
        assert_eq!(title_body["Properties"]["RpsTicket"], "t=msa-tok");
        assert_eq!(title_body["Properties"]["SiteName"], "user.auth.xboxlive.com");
        assert_eq!(title_body["Properties"]["ProofKey"]["kty"], "EC");
        assert_eq!(title_body["Properties"]["ProofKey"]["crv"], "P-256");
        assert_eq!(title_body["Properties"]["ProofKey"]["use"], "sig");
        assert_eq!(title_body["Properties"]["ProofKey"]["alg"], "ES256");
    }

    #[test]
    fn title_managed_unlock_recovers_from_http_412_and_truncates_http_body() {
        use std::cell::RefCell;
        struct Mock412 {
            seen_auth: RefCell<Vec<String>>,
        }
        impl UnlockWire for Mock412 {
            fn put_achievement_progress(
                &self,
                auth: &str,
                _url: &str,
                _body: V,
            ) -> Result<u16, UnlockError> {
                self.seen_auth.borrow_mut().push(auth.to_owned());
                if auth == "XBL3.0 x=sample;test-xsts" {
                    Err(UnlockError::Http(
                        412,
                        with_body_snippet(
                            "Xbox rejected the achievement progress update.",
                            r#"{"code":48,"source":"Progress","description":"The requesting user does not have access to the sandbox."}"#,
                        ),
                    ))
                } else {
                    assert_eq!(auth, "XBL3.0 x=differentuhs;sisu-xsts");
                    Ok(200)
                }
            }
            fn post_event_unlock(
                &self,
                _auth: &str,
                _tickets: &str,
                _url: &str,
                _body: V,
            ) -> Result<u16, UnlockError> {
                unreachable!()
            }
        }
        let session = logged();
        let mock = Mock412 {
            seen_auth: RefCell::new(vec![]),
        };
        let req = UnlockRequest {
            title_id: 42,
            scid: ID.into(),
            achievement_id: "7".into(),
            achievement_name: "SandboxTest".into(),
            legacy_360: false,
            method: UnlockMethod::TitleManaged,
            method_confirmed: true,
            event_payloads: vec![],
        };
        let out = unlock_achievement_with(
            &mock,
            &session,
            &req,
            "x/scid/7",
            None,
            None,
            |exclude, _| {
                assert_eq!(exclude, Some("XBL3.0 x=sample;test-xsts"));
                Ok(SandboxAuth {
                    cred: Xbl3Credential {
                        uhs: "differentuhs".into(),
                        not_after: SystemTime::now() + Duration::from_secs(3600),
                        token: "sisu-xsts".into(),
                    },
                    xuid: session.uid.clone(),
                    source: "xbox-pc-app",
                    sandbox: "RETAIL".into(),
                })
            },
            |_| unreachable!(),
            |_| unreachable!(),
            |_| {
                Ok(Some(AchievementProgressSnapshot {
                    state: "Achieved".into(),
                    progress: "Earned".into(),
                }))
            },
            |_, _| Ok(()),
            &Stop::default(),
        )
        .unwrap();
        assert!(out.confirmed);
        assert!(!out.event_fallback_used);
        assert_eq!(
            *mock.seen_auth.borrow(),
            vec![
                "XBL3.0 x=sample;test-xsts".to_owned(),
                "XBL3.0 x=differentuhs;sisu-xsts".to_owned()
            ]
        );

        // Must never silently reuse the identical token on 412.
        let dup_mock = Mock412 {
            seen_auth: RefCell::new(vec![]),
        };
        let dup_err = unlock_achievement_with(
            &dup_mock,
            &session,
            &req,
            "x/scid/7",
            None,
            None,
            |_, _| {
                Ok(SandboxAuth {
                    cred: Xbl3Credential {
                        uhs: "sample".into(),
                        not_after: SystemTime::now() + Duration::from_secs(3600),
                        token: "test-xsts".into(),
                    },
                    xuid: session.uid.clone(),
                    source: "sisu",
                    sandbox: "RETAIL".into(),
                })
            },
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_, _| Ok(()),
            &Stop::default(),
        )
        .unwrap_err();
        assert_eq!(dup_mock.seen_auth.borrow().len(), 1);
        assert!(dup_err.contains("HTTP 412"));
        assert!(dup_err.contains("auth=session-user-only, sandbox=RETAIL"));
        assert!(dup_err.contains("upgrade=skipped:same-token"));

        // Must surface expired and account-mismatch skip reasons in the returned 412 error.
        let exp_mock = Mock412 {
            seen_auth: RefCell::new(vec![]),
        };
        let exp_err = unlock_achievement_with(
            &exp_mock,
            &session,
            &req,
            "x/scid/7",
            None,
            None,
            |_, _| {
                Ok(SandboxAuth {
                    cred: Xbl3Credential {
                        uhs: "sample".into(),
                        not_after: SystemTime::now(),
                        token: "expired-xsts".into(),
                    },
                    xuid: session.uid.clone(),
                    source: "sisu",
                    sandbox: "RETAIL".into(),
                })
            },
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_, _| Ok(()),
            &Stop::default(),
        )
        .unwrap_err();
        assert!(exp_err.contains("upgrade=skipped:expired"));

        let mismatch_mock = Mock412 {
            seen_auth: RefCell::new(vec![]),
        };
        let mismatch_err = unlock_achievement_with(
            &mismatch_mock,
            &session,
            &req,
            "x/scid/7",
            None,
            None,
            |_, _| {
                Ok(SandboxAuth {
                    cred: Xbl3Credential {
                        uhs: "otheruser".into(),
                        not_after: SystemTime::now() + Duration::from_secs(3600),
                        token: "other-xsts".into(),
                    },
                    xuid: "9999999999999999".into(),
                    source: "sisu",
                    sandbox: "RETAIL".into(),
                })
            },
            |_| unreachable!(),
            |_| unreachable!(),
            |_| unreachable!(),
            |_, _| Ok(()),
            &Stop::default(),
        )
        .unwrap_err();
        assert!(mismatch_err.contains("upgrade=skipped:account-mismatch"));

        // Unconfirmed title returning 412 falls back to EventBased when event payloads exist,
        // and surfaces explicit EventBased guidance when no event payloads exist.
        struct Always412WithEvents {
            puts: RefCell<usize>,
            events: RefCell<usize>,
        }
        impl UnlockWire for Always412WithEvents {
            fn put_achievement_progress(
                &self,
                _auth: &str,
                _url: &str,
                _body: V,
            ) -> Result<u16, UnlockError> {
                *self.puts.borrow_mut() += 1;
                Err(UnlockError::Http(412, "sandbox denied".into()))
            }
            fn post_event_unlock(
                &self,
                _auth: &str,
                _tickets: &str,
                _url: &str,
                _body: V,
            ) -> Result<u16, UnlockError> {
                *self.events.borrow_mut() += 1;
                Ok(200)
            }
        }
        let unconfirmed_req = UnlockRequest {
            method_confirmed: false,
            ..req.clone()
        };
        let ev_tok = Arc::new(Xbl3Credential {
            uhs: "sample".into(),
            not_after: SystemTime::now() + Duration::from_secs(3600),
            token: "ev-tok".into(),
        });
        let fb_wire = Always412WithEvents {
            puts: RefCell::new(0),
            events: RefCell::new(0),
        };
        let fb_out = unlock_achievement_with(
            &fb_wire,
            &session,
            &unconfirmed_req,
            "x/scid/7",
            Some(ev_tok),
            None,
            |_, _| {
                Ok(SandboxAuth {
                    cred: Xbl3Credential {
                        uhs: "sample".into(),
                        not_after: SystemTime::now() + Duration::from_secs(3600),
                        token: "sisu-xsts".into(),
                    },
                    xuid: session.uid.clone(),
                    source: "sisu",
                    sandbox: "RETAIL".into(),
                })
            },
            |_| Ok(vec![json!({"name": "CatalogEvent"})]),
            |_| unreachable!(),
            |_| {
                Ok(Some(AchievementProgressSnapshot {
                    state: "Achieved".into(),
                    progress: "Earned".into(),
                }))
            },
            |_, _| Ok(()),
            &Stop::default(),
        )
        .unwrap();
        assert!(fb_out.confirmed);
        assert!(fb_out.event_fallback_used);
        assert_eq!(*fb_wire.puts.borrow(), 2);
        assert_eq!(*fb_wire.events.borrow(), 1);

        let no_ev_wire = Always412WithEvents {
            puts: RefCell::new(0),
            events: RefCell::new(0),
        };
        let guidance_err = unlock_achievement_with(
            &no_ev_wire,
            &session,
            &unconfirmed_req,
            "x/scid/7",
            None,
            None,
            |_, _| Err("no wam".into()),
            |_| Err("no catalog entry".into()),
            |_| unreachable!(),
            |_| unreachable!(),
            |_, _| Ok(()),
            &Stop::default(),
        )
        .unwrap_err();
        assert!(guidance_err.contains("SharedUnlockMethods"));
        assert!(guidance_err.contains("EventBased"));
        assert!(guidance_err.contains("sandbox=RETAIL"));
        assert!(guidance_err.contains("upgrade=failed:no wam"));

        let long = "a".repeat(300);
        let clipped = summarize_http_body(&format!("  line1\n  {long}  "));
        assert!(clipped.ends_with('…'));
        assert!(clipped.chars().count() == 241);
        assert!(!clipped.contains('\n'));
    }

    #[test]
    fn xbox_pc_app_authorization_extraction_and_ranking() {
        assert_eq!(
            extract_xbl_authorization(b"XBL3.0 x=123456;tok.abc.def\"trailing").as_deref(),
            Some("XBL3.0 x=123456;tok.abc.def")
        );
        assert!(extract_xbl_authorization(b"XBL3.0 x=;missinguhs").is_none());
        assert!(extract_xbl_authorization(b"XBL3.0 x=123;").is_none());
        assert!(extract_xbl_authorization(b"Bearer abc").is_none());

        let frequent = "XBL3.0 x=111111;frequent_opaque_token".to_owned();
        let single = "XBL3.0 x=222222;single_opaque_token".to_owned();
        let ranked = select_xbox_pc_app_candidates(vec![
            single.clone(),
            frequent.clone(),
            frequent.clone(),
            frequent.clone(),
            frequent.clone(),
            "not-a-token".into(),
        ]);
        assert_eq!(ranked, vec![frequent, single]);
    }

    #[test]
    #[ignore = "explicit public Xbox Store request"]
    fn public_listing() {
        let p = store("9NKX70BBCDRN", &Stop::default()).unwrap();
        assert!(p.title.contains("Forza Horizon 5"));
        assert_eq!(p.id, "9NKX70BBCDRN");
        assert!(p.details.len() >= 2);
        println!("Verified {} · {} public fields", p.title, p.details.len());
    }
}
