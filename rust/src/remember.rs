//! Native's private sign-in state. The app never saves the Xbox access header.
use crate::data::{Db, R};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::{LocalFree, HLOCAL},
        Security::Cryptography::{
            CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
        },
    },
};
use zeroize::{Zeroize, Zeroizing};

const KEY: &str = "entra-resume-v1";
const EVENT_TOKEN_KEY: &str = "xbox-event-token-v1";
const BAD: &str = "Windows could not read this saved sign-in. Forget it and sign in again.";
const SAVE: &str = "Windows could not protect this sign-in. Automatic sign-in is off.";
const LIMIT: usize = 96 * 1024;
const CHANGED: &str = "Saved sign-in changed in another window. Sign in again.";

#[derive(Serialize, Deserialize)]
pub struct SavedEventToken {
    pub xuid: String,
    pub uhs: String,
    pub token: String,
    pub not_after_unix: u64,
}
impl Drop for SavedEventToken {
    fn drop(&mut self) {
        self.token.zeroize();
    }
}

pub fn save_event_token(db: &Db, xuid: &str, cred: &crate::xbox::Xbl3Credential) -> R<()> {
    let not_after_unix = cred
        .not_after
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let payload = SavedEventToken {
        xuid: xuid.to_owned(),
        uhs: cred.uhs.clone(),
        token: cred.token.clone(),
        not_after_unix,
    };
    let plain = Zeroizing::new(serde_json::to_vec(&payload).map_err(|_| SAVE)?);
    let sealed = STANDARD.encode(protect(&plain, true)?.as_slice());
    db.set("pref", EVENT_TOKEN_KEY, &sealed)
}

pub fn load_event_token(db: &Db) -> Option<(String, crate::xbox::Xbl3Credential)> {
    let raw = db.get("pref", EVENT_TOKEN_KEY);
    if raw.is_empty() || raw.len() > LIMIT * 2 {
        return None;
    }
    let decoded = STANDARD.decode(raw).ok()?;
    let plain = protect(&decoded, false).ok()?;
    let saved: SavedEventToken = serde_json::from_slice(&plain).ok()?;
    if saved.uhs.is_empty() || saved.token.is_empty() {
        return None;
    }
    let not_after = std::time::UNIX_EPOCH + std::time::Duration::from_secs(saved.not_after_unix);
    Some((
        saved.xuid.clone(),
        crate::xbox::Xbl3Credential {
            uhs: saved.uhs.clone(),
            not_after,
            token: saved.token.clone(),
        },
    ))
}

pub fn clear_event_token(db: &Db) -> R<()> {
    db.set("pref", EVENT_TOKEN_KEY, "")
        .map_err(|_| "Could not remove the saved event token.".into())
}

#[derive(Clone, Serialize, Deserialize)]
pub enum Method {
    Windows(String), // opaque WebAccount.Id for FindAccountAsync
    Browser(String), // only our own client’s OAuth refresh credential
}
impl Drop for Method {
    fn drop(&mut self) {
        match self {
            Self::Windows(s) | Self::Browser(s) => s.zeroize(),
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Saved {
    pub app: String,
    pub user: String,
    pub method: Method,
}

fn protect(bytes: &[u8], encrypt: bool) -> R<Zeroizing<Vec<u8>>> {
    let error = if encrypt { SAVE } else { BAD };
    if bytes.is_empty() || bytes.len() > LIMIT {
        return Err(error.into());
    }
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // Both DPAPI calls treat the input as read-only. Their output belongs to LocalFree.
    unsafe {
        if encrypt {
            CryptProtectData(
                &input,
                PCWSTR::null(),
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
        .map_err(|_| error)?;
        if output.pbData.is_null() {
            return Err(error.into());
        }
        let out = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let result = Zeroizing::new(out.to_vec());
        out.zeroize();
        let _ = LocalFree(Some(HLOCAL(output.pbData.cast())));
        if result.is_empty() || result.len() > LIMIT {
            return Err(error.into());
        }
        Ok(result)
    }
}

pub fn current(db: &Db) -> String {
    db.get("pref", KEY)
}
pub fn clear(db: &Db) -> R<()> {
    db.set("pref", KEY, "")
        .map_err(|_| "Could not remove the saved sign-in. Please retry.".into())
}
pub fn seal(value: &Saved) -> R<String> {
    let plain = Zeroizing::new(serde_json::to_vec(value).map_err(|_| SAVE)?);
    Ok(STANDARD.encode(protect(&plain, true)?.as_slice()))
}
pub fn open(value: &str, app: &str) -> R<Saved> {
    if value.len() > LIMIT * 2 || !crate::xbox::client_id(app) {
        return Err(BAD.into());
    }
    let plain = protect(&STANDARD.decode(value).map_err(|_| BAD)?, false)?;
    let saved: Saved = serde_json::from_slice(&plain).map_err(|_| BAD)?;
    let data = match &saved.method {
        Method::Windows(s) | Method::Browser(s) => s,
    };
    if !saved.app.eq_ignore_ascii_case(app)
        || data.is_empty()
        || saved.user.parse::<u64>().unwrap_or_default() == 0
    {
        return Err("Saved account or application changed. Sign in again.".into());
    }
    Ok(saved)
}

// Commit only on the UI thread after delivery. A cancelled job cannot recreate
// a signed-out session, even if another instance signed out during a refresh.
pub fn replace(db: &Db, old: &str, new: &str) -> R<()> {
    let count = if old.is_empty() {
        db.conn.execute(
            "INSERT OR IGNORE INTO items(k,id,v) VALUES('pref',?1,?2)",
            (KEY, new),
        )
    } else {
        db.conn.execute(
            "UPDATE items SET v=?2 WHERE k='pref' AND id=?1 AND v=?3",
            (KEY, new, old),
        )
    }
    .map_err(|_| "Could not update the saved sign-in.")?;
    if count == 1 {
        Ok(())
    } else {
        Err(CHANGED.into())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dpapi_event_token_roundtrip_and_clear() {
        let db = Db::open(None).unwrap();
        let cred = crate::xbox::Xbl3Credential {
            uhs: "123456789".into(),
            not_after: std::time::SystemTime::now() + std::time::Duration::from_secs(3600),
            token: "sample-event-token-value".into(),
        };
        save_event_token(&db, "2535412345678901", &cred).unwrap();
        let (xuid, loaded) = load_event_token(&db).expect("loaded event token");
        assert_eq!(xuid, "2535412345678901");
        assert_eq!(loaded.uhs, "123456789");
        assert_eq!(loaded.token, "sample-event-token-value");
        clear_event_token(&db).unwrap();
        assert!(load_event_token(&db).is_none());
    }
}
