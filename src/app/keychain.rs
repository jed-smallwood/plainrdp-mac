//! Passwords in the user's keychain.
//!
//! Those for signing in are kept by computer and user rather than by connection,
//! so renaming a connection keeps its password, and connections to the same
//! account share one.

use security_framework::passwords::{delete_generic_password, get_generic_password, set_generic_password};

use crate::managers;
use crate::profile::{DesktopLogin, Profile};

const SIGN_IN: &str = "PlainRDP";
const DESKTOP_LOGIN: &str = "PlainRDP Desktop Login";

/// With the account before it, on a line of its own, so that a password isn't sent
/// to another account after an edit.
const SSH: &str = "PlainRDP SSH";

/// errSecItemNotFound
const NOT_FOUND: i32 = -25300;

fn account(p: &Profile) -> Option<String> {
    (!p.host.is_empty() && !p.username.is_empty()).then(|| format!("{}@{}", p.display_user(), p.host.to_lowercase()))
}

/// None too if the user doesn't let PlainRDP read it.
fn read(service: &str, account: &str) -> Option<String> {
    match get_generic_password(service, account) {
        Ok(found) => String::from_utf8(found).ok(),
        Err(e) => {
            if e.code() != NOT_FOUND {
                eprintln!("plainrdp: couldn't read a password: {e}");
            }
            None
        }
    }
}

fn forget(service: &str, account: &str) {
    if let Err(e) = delete_generic_password(service, account)
        && e.code() != NOT_FOUND
    {
        eprintln!("plainrdp: couldn't delete a password: {e}");
    }
}

pub fn password(p: &Profile) -> Option<String> {
    read(SIGN_IN, &account(p)?)
}

/// An empty password is forgotten.
pub fn set_password(p: &Profile, password: &str) -> Result<(), String> {
    let Some(account) = account(p) else { return Ok(()) };
    if password.is_empty() {
        forget(SIGN_IN, &account);
        return Ok(());
    }
    set_generic_password(SIGN_IN, &account, password.as_bytes()).map_err(|e| e.to_string())
}

/// Forgets the password unless one of `others` signs in with it too.
pub fn forget_unless_used(p: &Profile, others: &[Profile]) {
    if let Some(account) = account(p)
        && !others.iter().any(|o| o.same_account(p))
    {
        forget(SIGN_IN, &account);
    }
}

/// The one typed into a login screen in the remote desktop, which belongs to one
/// connection.
pub fn desktop_password(id: &str) -> Option<String> {
    if id.is_empty() { None } else { read(DESKTOP_LOGIN, id) }
}

pub fn set_desktop_password(id: &str, password: &str) -> Result<(), String> {
    if id.is_empty() {
        return Ok(());
    }
    if password.is_empty() {
        forget(DESKTOP_LOGIN, id);
        return Ok(());
    }
    set_generic_password(DESKTOP_LOGIN, id, password.as_bytes()).map_err(|e| e.to_string())
}

/// The password that signs in over SSH, to share keys (see `sshkeys`).
pub fn ssh_password(id: &str, account: &str) -> Option<String> {
    if id.is_empty() {
        return None;
    }
    let kept = read(SSH, id)?;
    let (kept_for, password) = kept.split_once('\n')?;
    (kept_for == account).then(|| password.to_string())
}

/// An empty password is forgotten.
pub fn set_ssh_password(id: &str, account: &str, password: &str) -> Result<(), String> {
    if id.is_empty() {
        return Ok(());
    }
    if password.is_empty() {
        forget(SSH, id);
        return Ok(());
    }
    set_generic_password(SSH, id, format!("{account}\n{password}").as_bytes()).map_err(|e| e.to_string())
}

/// What to type into the remote desktop's login screen: the user name, unless
/// only the password is wanted, and the password. It may have to wait for a
/// password manager: call it off the main thread.
pub fn desktop_login(p: &Profile) -> Result<(Option<String>, String), String> {
    let (user, password) = match &p.desktop_login {
        DesktopLogin::None => return Err("This connection has no desktop login. Add one in Edit Connection.".into()),
        DesktopLogin::Own => (
            p.desktop_user.clone(),
            desktop_password(&p.id)
                .ok_or("No desktop password is saved for this connection. Enter it in Edit Connection.")?,
        ),
        DesktopLogin::Manager(reference) => {
            let (user, password) = managers::read_login(reference)?;
            (user.unwrap_or_else(|| p.desktop_user.clone()), password)
        }
    };
    if p.desktop_password_only {
        return Ok((None, password));
    }
    // Login screens want a plain name, without the domain.
    let user = user.rsplit('\\').next().unwrap_or_default().trim().to_string();
    if user.is_empty() {
        return Err(
            "The desktop login has no user name. Add one in Edit Connection, or choose to type only the password."
                .into(),
        );
    }
    Ok((Some(user), password))
}
