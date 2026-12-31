//! Microsoft Entra public desktop client. No account enumeration or fallback
//! to an unrelated Windows account when the selected account is absent.
use crate::{
    data::R,
    xbox::{guid, is_xbox_app_client, Stop, SCOPE},
};
use std::{
    sync::atomic::Ordering,
    thread,
    time::{Duration, Instant},
};
use windows::{
    core::{factory, Error, RuntimeType, HSTRING},
    Security::{
        Authentication::Web::Core::{
            WebAuthenticationCoreManager as Manager, WebTokenRequest, WebTokenRequestResult,
            WebTokenRequestStatus as Status,
        },
        Credentials::WebAccountProvider,
    },
    Win32::{
        Foundation::HWND,
        System::WinRT::{
            IWebAuthenticationCoreManagerInterop, RoInitialize, RoUninitialize,
            RO_INIT_MULTITHREADED,
        },
    },
};
use windows_future::{AsyncStatus, IAsyncOperation};
use zeroize::Zeroizing;

struct Apartment;
impl Apartment {
    fn enter() -> R<Self> {
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.map_err(error)?;
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}
fn error(e: Error) -> String {
    format!(
        "Windows sign-in stopped (0x{:08X}). Check registration or try the browser.",
        e.code().0
    )
}
fn wait<T: RuntimeType + 'static>(op: IAsyncOperation<T>, stop: &Stop) -> R<T> {
    let start = Instant::now();
    while op.Status().map_err(error)? == AsyncStatus::Started {
        if stop.load(Ordering::Acquire) || start.elapsed() >= Duration::from_secs(180) {
            let _ = op.Cancel();
            return Err("Windows sign-in was cancelled or timed out.".into());
        }
        thread::sleep(Duration::from_millis(75));
    }
    op.GetResults().map_err(error)
}
fn provider_for(authority: &str, stop: &Stop) -> R<WebAccountProvider> {
    wait(
        Manager::FindAccountProviderWithAuthorityAsync(
            &HSTRING::from(authority),
            &HSTRING::from("consumers"),
        )
        .map_err(error)?,
        stop,
    )
}
fn provider(stop: &Stop) -> R<WebAccountProvider> {
    provider_for("https://login.microsoft.com", stop)
}
pub fn available(stop: &Stop) -> R<()> {
    let _apartment = Apartment::enter()?;
    let _provider = provider(stop)?;
    let _: IWebAuthenticationCoreManagerInterop = factory::<Manager, _>().map_err(error)?;
    Ok(())
}
pub enum Mode<'a> {
    Choose(isize),
    Silent(&'a str),
}
pub fn request(app: &str, mode: Mode<'_>, stop: &Stop) -> R<(Zeroizing<String>, String)> {
    let is_xbox_app = is_xbox_app_client(app);
    if !guid(app) && !is_xbox_app {
        return Err("Enter the Application (client) ID from your Entra registration.".into());
    }
    if stop.load(Ordering::Acquire) {
        return Err("Sign-in cancelled.".into());
    }
    let _apartment = Apartment::enter()?;
    let provider = if is_xbox_app {
        provider_for("https://login.live.com", stop)?
    } else {
        provider(stop)?
    };
    let scope = if is_xbox_app {
        "service::user.auth.xboxlive.com::MBI_SSL"
    } else {
        SCOPE
    };
    let request = WebTokenRequest::Create(&provider, &HSTRING::from(scope), &HSTRING::from(app))
        .map_err(error)?;
    let pending: IAsyncOperation<WebTokenRequestResult> = match mode {
        Mode::Choose(hwnd) => {
            if is_xbox_app {
                let found = wait(
                    Manager::FindAllAccountsWithClientIdAsync(&provider, &HSTRING::from(app))
                        .map_err(error)?,
                    stop,
                )?;
                let accounts = found.Accounts().map_err(error)?;
                if accounts.Size().map_err(error)? == 0 {
                    return Err("No signed-in Windows Xbox account found. Sign in to the Xbox app or Windows first.".into());
                }
                let account = accounts.GetAt(0).map_err(error)?;
                Manager::GetTokenSilentlyWithWebAccountAsync(&request, &account).map_err(error)?
            } else {
                if hwnd == 0 || stop.load(Ordering::Acquire) {
                    return Err("Open the app and try again.".into());
                }
                let desktop: IWebAuthenticationCoreManagerInterop =
                    factory::<Manager, _>().map_err(error)?;
                // This HWND belongs to the Slint window that initiated the operation.
                unsafe { desktop.RequestTokenForWindowAsync(HWND(hwnd as *mut _), &request) }
                    .map_err(error)?
            }
        }
        Mode::Silent(id) => {
            if id.is_empty() {
                return Err("Sign in with Windows again.".into());
            }
            let selected = wait(
                Manager::FindAccountAsync(&provider, &HSTRING::from(id)).map_err(error)?,
                stop,
            )
            .map_err(|_| "The saved Windows account is unavailable. Sign in again.")?;
            if selected.Id().map_err(error)?.to_string() != id {
                return Err("The Windows account changed. Sign in again.".into());
            }
            Manager::GetTokenSilentlyWithWebAccountAsync(&request, &selected).map_err(error)?
        }
    };
    let result = wait(pending, stop)?;
    match result.ResponseStatus().map_err(error)? {
        Status::Success => {}
        Status::UserCancel => return Err("Windows sign-in cancelled.".into()),
        Status::UserInteractionRequired | Status::AccountSwitch => {
            return Err(
                "Windows needs your confirmation. Open Xbox & tools and sign in again.".into(),
            )
        }
        _ => {
            let code = result
                .ResponseError()
                .and_then(|e| e.ErrorCode())
                .unwrap_or_default();
            return Err(format!("Windows declined sign-in (0x{code:08X}). Check the app’s broker redirect or try the browser."));
        }
    }
    let rows = result.ResponseData().map_err(error)?;
    if rows.Size().map_err(error)? != 1 {
        return Err("Choose a single account and try again.".into());
    }
    let row = rows.GetAt(0).map_err(error)?;
    let id = row
        .WebAccount()
        .and_then(|a| a.Id())
        .map_err(error)?
        .to_string();
    if id.is_empty() || matches!(mode, Mode::Silent(previous) if previous != id) {
        return Err("Windows account verification failed. Sign in again.".into());
    }
    let token = Zeroizing::new(row.Token().map_err(error)?.to_string());
    if token.is_empty() {
        return Err("Windows returned no sign-in. Try the browser.".into());
    }
    Ok((token, id))
}

/// Silently acquire MSA RPS tickets for all signed-in Windows accounts registered for
/// `XBOX_APP_CLIENT_ID` (`000000004424da1f`), matching `WamEventTokens.AcquireAsync`.
/// Callers MUST verify the Xbox XUID against the active session rather than choosing by order.
pub fn request_all_xbox_app(stop: &Stop) -> R<Vec<Zeroizing<String>>> {
    if stop.load(Ordering::Acquire) {
        return Err("Sign-in cancelled.".into());
    }
    let _apartment = Apartment::enter()?;
    let provider = provider_for("https://login.live.com", stop)?;
    let app = crate::xbox::XBOX_APP_CLIENT_ID;
    let found = wait(
        Manager::FindAllAccountsWithClientIdAsync(&provider, &HSTRING::from(app)).map_err(error)?,
        stop,
    )?;
    let accounts = found.Accounts().map_err(error)?;
    let count = accounts.Size().map_err(error)?;
    let mut tokens = Vec::new();
    for idx in 0..count {
        if stop.load(Ordering::Acquire) {
            return Err("Sign-in cancelled.".into());
        }
        let Ok(account) = accounts.GetAt(idx) else {
            continue;
        };
        let Ok(request) = WebTokenRequest::Create(
            &provider,
            &HSTRING::from("service::user.auth.xboxlive.com::MBI_SSL"),
            &HSTRING::from(app),
        ) else {
            continue;
        };
        let Ok(pending) = Manager::GetTokenSilentlyWithWebAccountAsync(&request, &account) else {
            continue;
        };
        let Ok(result) = wait(pending, stop) else {
            continue;
        };
        if result.ResponseStatus().ok() != Some(Status::Success) {
            continue;
        }
        let Ok(rows) = result.ResponseData() else {
            continue;
        };
        if rows.Size().ok().unwrap_or(0) == 0 {
            continue;
        }
        if let Ok(row) = rows.GetAt(0) {
            if let Ok(tok) = row.Token() {
                let s = tok.to_string();
                if !s.is_empty() {
                    tokens.push(Zeroizing::new(s));
                }
            }
        }
    }
    if tokens.is_empty() {
        return Err("No signed-in Windows Xbox account found.".into());
    }
    Ok(tokens)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_missing_application_before_broker_access() {
        assert!(request("", Mode::Choose(0), &Stop::default()).is_err());
    }
    #[test]
    #[ignore = "Checks Windows provider availability without requesting an account or token"]
    fn windows_consumer_provider_and_desktop_interface() {
        available(&Stop::default()).unwrap()
    }
}
