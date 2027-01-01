//! Sharing SSH keys, in a session's window: starting it once the session is
//! connected, asking what it needs to know, and saying when a key is used and what
//! went wrong. The session goes on as usual without it. `sshkeys` does the work.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::window::{self, Session};
use super::{keychain, on_main, prompts, proton};
use crate::managers;
use crate::profile::{DesktopLogin, Profile};
use crate::sshkeys::gate::{Purpose, Used};
use crate::sshkeys::{self, Answer, Ask, Handle, Link, Question, agent};

/// Asks about sharing keys with one account. On the link's threads.
struct Asker {
    session: u32,
    link: Handle,
    profile: Profile,
    account: String,
    /// How many saved passwords have been tried.
    tried: AtomicU8,
    /// A password to remember, once it has worked.
    remember: Mutex<Option<String>>,
}

impl Asker {
    /// Has the main thread ask, and waits. None if the session went away.
    fn on_session<T: Send + 'static>(&self, ask: impl FnOnce(&Session, Sender<T>) + Send + 'static) -> Option<T> {
        let (sender, answer) = mpsc::channel();
        let id = self.session;
        on_main(move || {
            if let Some(session) = window::find(id) {
                session.show();
                ask(&session, sender);
            }
        });
        loop {
            match answer.recv_timeout(Duration::from_millis(200)) {
                Ok(answer) => return Some(answer),
                Err(RecvTimeoutError::Timeout) if !self.link.is_stopped() => {}
                Err(_) => return None,
            }
        }
    }

    fn ask(&self, question: Question) -> Answer {
        match question {
            Question::HostKey(said) => self.confirm(
                "Check the SSH Identity",
                format!(
                    "Sharing your SSH keys uses SSH beside the desktop, and this Mac hasn’t used it with {} before. \
                     Check the fingerprint if you can.\n\n{}",
                    self.profile.name,
                    fingerprint(&said)
                ),
                ["Trust", "Don’t Connect"],
            ),
            Question::Setup => self.confirm(
                "Set Up SSH Keys?",
                format!(
                    "Git on {} will use this Mac’s keys while you’re connected. For that, PlainRDP adds a file, \
                     plainrdp.conf, to the .ssh folder of {}, and a line for it to the SSH config there.",
                    self.profile.name, self.account
                ),
                ["Set Up", "Not Now"],
            ),
            Question::Password => self.password(),
            Question::Other(prompt) => self.secret("SSH Sign-In", prompt.trim().to_string(), false),
        }
    }

    /// A saved SSH password, then the desktop login's, then one asked for.
    fn password(&self) -> Answer {
        if self.tried.load(Ordering::SeqCst) == 0 {
            self.tried.store(1, Ordering::SeqCst);
            if let Some(password) = keychain::ssh_password(&self.profile.id, &self.account) {
                return Answer::Text(password);
            }
        }
        if self.tried.load(Ordering::SeqCst) == 1 {
            self.tried.store(2, Ordering::SeqCst);
            if self.profile.desktop_login != DesktopLogin::None {
                let mut p = self.profile.clone();
                p.desktop_password_only = true;
                if let Ok((_, password)) = keychain::desktop_login(&p) {
                    return Answer::Text(password);
                }
            }
        }
        let again = self.tried.swap(3, Ordering::SeqCst) == 3;
        let text = if again {
            format!("That didn’t work. Enter the password of {}.", self.account)
        } else {
            format!("Enter the password of {} to share your SSH keys with it.", self.account)
        };
        self.secret("Sign In over SSH", text, !self.profile.id.is_empty())
    }

    fn confirm(&self, title: &'static str, text: String, [yes, no]: [&'static str; 2]) -> Answer {
        let answer = self.on_session(move |session, sender| {
            let id = session.id;
            let sheet = prompts::confirm(&session.window(), title, &text, yes, no, move |ok| {
                forget_sheet(id);
                let _ = sender.send(ok);
            });
            session.set_sheet(Some(sheet));
        });
        if answer == Some(true) { Answer::Yes } else { Answer::No }
    }

    fn secret(&self, title: &'static str, text: String, can_remember: bool) -> Answer {
        let answer = self.on_session(move |session, sender| {
            let id = session.id;
            let sheet = prompts::secret(&session.window(), title, &text, can_remember, move |answer| {
                forget_sheet(id);
                let _ = sender.send(answer);
            });
            session.set_sheet(Some(sheet));
        });
        let Some(Some((text, remember))) = answer else {
            return Answer::No;
        };
        *self.remember.lock().unwrap() = remember.then(|| text.clone());
        Answer::Text(text)
    }

    /// Git there can use the keys now.
    fn ready(&self, set_up: bool) {
        if let Some(password) = self.remember.lock().unwrap().take()
            && let Err(e) = keychain::set_ssh_password(&self.profile.id, &self.account, &password)
        {
            notice(self.session, format!("Couldn’t save the SSH password: {e}"), None);
        }
        if set_up {
            notice(
                self.session,
                format!("Git on {} can now use your SSH keys", self.profile.name),
                None,
            );
        }
    }
}

fn forget_sheet(id: u32) {
    if let Some(session) = window::find(id) {
        session.set_sheet(None);
    }
}

/// Says something over the session. Any thread.
fn notice(id: u32, text: String, details: Option<String>) {
    on_main(move || {
        if let Some(session) = window::find(id) {
            session.notice(&text, details);
        }
    });
}

/// Shares SSH keys with a session that has connected, if its connection says to.
/// Dropping the link stops.
pub fn share(session: &Session) -> Option<Link> {
    let p = session.profile();
    if !p.ssh_keys {
        return None;
    }
    let link = Link::default();
    let (id, handle) = (session.id, link.handle());
    std::thread::spawn(move || {
        let name = p.name.clone();
        let Err(message) = run(id, &handle, p) else { return };
        on_main(move || {
            // Not if it was stopped meanwhile.
            let Some(session) = window::find(id).filter(|s| s.shares_keys()) else {
                return;
            };
            // Signed out of Proton Pass: sign in here, then try again.
            if managers::needs_proton_sign_in(&message) {
                proton::sign_in(&session.window(), move |ok| {
                    if let Some(session) = window::find(id).filter(|s| ok && s.shares_keys()) {
                        session.share_keys();
                    }
                });
                return;
            }
            session.notice(&format!("SSH keys aren’t shared with {name}"), Some(message));
        });
    });
    Some(link)
}

fn run(id: u32, link: &Handle, p: Profile) -> Result<(), String> {
    let agents = agent::find()?;
    let target = sshkeys::target(&p)?;
    if link.is_stopped() {
        return Ok(());
    }
    let name = p.name.clone();
    let asker = Arc::new(Asker {
        session: id,
        link: link.clone(),
        profile: p,
        account: target.account.clone(),
        tried: AtomicU8::new(0),
        remember: Mutex::default(),
    });
    let ask: Ask = {
        let asker = asker.clone();
        Arc::new(move |question| asker.ask(question))
    };
    let used: Used = Arc::new(move |key, purpose| notice(id, key_used(&name, &key.name, &purpose), None));
    link.run(&target, agents, &ask, used, |set_up| asker.ready(set_up))
}

/// Says that a key was used.
fn key_used(computer: &str, key: &str, purpose: &Purpose) -> String {
    let key = if key.is_empty() {
        "a key without a name".to_string()
    } else {
        format!("“{key}”")
    };
    let what = match purpose {
        Purpose::SignIn(user) if user == "git" => "to sign in to a Git server".to_string(),
        Purpose::SignIn(user) => format!("to sign in over SSH as “{user}”"),
        Purpose::Signature(kind) if kind == "git" => "to sign a Git commit or tag".to_string(),
        Purpose::Signature(kind) => format!("to sign something (“{kind}”)"),
        Purpose::Unknown => "to sign something PlainRDP doesn’t recognize".to_string(),
    };
    format!("{computer} used {key} {what}")
}

/// The part of ssh's question that identifies the server.
fn fingerprint(said: &str) -> String {
    let lines = said.lines().map(str::trim);
    let kept: Vec<&str> = lines
        .filter(|l| !l.is_empty() && !l.contains("continue connecting"))
        .collect();
    kept.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_a_key_is_for() {
        let used = |purpose| key_used("r2d2", "GitHub", &purpose);
        assert_eq!(
            used(Purpose::SignIn("git".into())),
            "r2d2 used “GitHub” to sign in to a Git server"
        );
        assert!(used(Purpose::SignIn("root".into())).contains("over SSH as “root”"));
        assert!(used(Purpose::Unknown).contains("doesn’t recognize"));
    }

    #[test]
    fn keeps_what_identifies_the_server() {
        let said = "The authenticity of host 'dev (192.0.2.1)' can't be established.\nED25519 key fingerprint is: \
                    SHA256:abc\nAre you sure you want to continue connecting (yes/no/[fingerprint])? ";
        assert_eq!(
            fingerprint(said),
            "The authenticity of host 'dev (192.0.2.1)' can't be established.\nED25519 key fingerprint is: SHA256:abc"
        );
    }
}
