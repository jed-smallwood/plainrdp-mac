//! How a session ended, in words.

#[derive(Debug, PartialEq, Eq)]
pub struct Ending {
    pub title: &'static str,
    pub message: String,
}

/// Whether signing in was what failed, so that a saved password isn't tried
/// again: that could lock the account.
pub fn is_refusal(error: &str) -> bool {
    [
        "LOGON_FAILURE",
        "WRONG_PASSWORD",
        "AUTHENTICATION_FAILED",
        "FRESH_CREDENTIALS_REQUIRED",
    ]
    .iter()
    .any(|n| error.contains(n))
}

/// Maps FreeRDP's error, such as ERRCONNECT_LOGON_FAILURE, and the server's
/// reason, such as ERRINFO_IDLE_TIMEOUT. `connected` says the desktop was
/// already open. None if there's nothing to say, such as after signing out.
pub fn classify(error: &str, info: &str, connected: bool, host: &str) -> Option<Ending> {
    let is = |names: &[&str]| names.iter().any(|n| error.contains(n));
    // FreeRDP usually gives the server's reason as the error.
    let reason = if error.starts_with("ERRINFO_") { error } else { info };
    let because = |names: &[&str]| names.iter().any(|n| reason.contains(n));

    let (title, message) = if is(&["LOGON_TYPE_NOT_GRANTED"]) {
        (
            "Access Denied",
            format!("This account isn’t allowed to use {host} remotely."),
        )
    } else if is(&["LOGON_FAILURE", "WRONG_PASSWORD", "AUTHENTICATION_FAILED"]) {
        (
            "Couldn’t Sign In",
            format!("{host} didn’t accept the user name or password."),
        )
    } else if is(&["ACCOUNT_LOCKED_OUT", "ACCOUNT_DISABLED", "ACCOUNT_EXPIRED"]) {
        (
            "Account Unavailable",
            "The account is locked, disabled or expired.".into(),
        )
    } else if is(&["PASSWORD_EXPIRED", "PASSWORD_MUST_CHANGE", "PASSWORD_CERTAINLY_EXPIRED"]) {
        (
            "Password Expired",
            "The password has to be changed before signing in.".into(),
        )
    } else if is(&["ACCOUNT_RESTRICTION", "INSUFFICIENT_PRIVILEGES", "ACCESS_DENIED"]) {
        ("Access Denied", format!("{host} doesn’t let this account connect."))
    } else if is(&["DNS_NAME_NOT_FOUND", "DNS_ERROR"]) {
        (
            "Computer Not Found",
            format!("There’s no computer called {host} on this network."),
        )
    } else if is(&["TLS_CONNECT_FAILED", "SECURITY_NEGO_CONNECT_FAILED"]) {
        (
            "Couldn’t Connect Securely",
            format!("{host} and PlainRDP couldn’t agree on a secure connection."),
        )
    } else if connected && is(&["CONNECT_TRANSPORT_FAILED", "CONNECT_FAILED"]) {
        ("Connection Lost", format!("The connection to {host} was lost."))
    } else if is(&["CONNECT_TRANSPORT_FAILED", "CONNECT_FAILED", "CONNECT_TIMEOUT"]) {
        (
            "No Answer",
            format!("{host} didn’t answer. Check that it’s on and that remote desktop is turned on there."),
        )
    } else if is(&["CONNECT_CANCELLED"]) {
        // The certificate was refused, or signing in cancelled.
        return None;
    } else if !error.is_empty() && !is(&["SUCCESS", "ERRINFO_"]) {
        (
            "Connection Failed",
            format!("The connection to {host} failed ({error})."),
        )
    } else if because(&["DISCONNECTED_BY_OTHER_CONNECTION"]) {
        ("Disconnected", "The desktop was opened from another computer.".into())
    } else if because(&["SERVER_SHUTDOWN"]) {
        ("Disconnected", format!("{host} is shutting down."))
    } else if because(&["SERVER_REBOOT"]) {
        ("Disconnected", format!("{host} is restarting."))
    } else if because(&["IDLE_TIMEOUT", "IDLE_SESSION_LIMIT"]) {
        (
            "Disconnected",
            format!("{host} ended the session because it wasn’t being used."),
        )
    } else if because(&["LOGON_TIMEOUT"]) {
        ("Disconnected", "Signing in took too long.".into())
    } else if reason.is_empty() || because(&["SUCCESS", "ERRINFO_NONE", "LOGOFF_BY_USER", "RPC_INITIATED"]) {
        return None;
    } else {
        ("Disconnected", format!("{host} ended the session ({reason})."))
    };
    Some(Ending { title, message })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_happened() {
        let title = |error, info, connected| classify(error, info, connected, "pc").map(|e| e.title);
        assert_eq!(
            title("ERRCONNECT_DNS_NAME_NOT_FOUND", "", false),
            Some("Computer Not Found")
        );
        assert_eq!(title("ERRCONNECT_LOGON_FAILURE", "", false), Some("Couldn’t Sign In"));
        assert_eq!(
            title("ERRCONNECT_LOGON_TYPE_NOT_GRANTED", "", false),
            Some("Access Denied")
        );
        assert_eq!(title("ERRCONNECT_CONNECT_FAILED", "", false), Some("No Answer"));
        assert_eq!(
            title("ERRCONNECT_CONNECT_TRANSPORT_FAILED", "", true),
            Some("Connection Lost")
        );
        assert_eq!(title("ERRCONNECT_CONNECT_CANCELLED", "", false), None);
        assert_eq!(title("ERRINFO_IDLE_TIMEOUT", "", true), Some("Disconnected"));
        assert_eq!(title("ERRINFO_LOGOFF_BY_USER", "", true), None);
        assert_eq!(title("", "", true), None);
    }
}
