//! One error type for everything the client can run into, sorted by what the caller should DO about it.
use std::fmt;

#[derive(Debug)]
pub enum Error {
    /// No device token stored: the person has to sign in.
    NotSignedIn,
    /// The server answered 401: the computer must be paired again. Never retry.
    SessionEnded,
    /// The file on the server moved on since the client last saw it (HTTP 409 `version_conflict`).
    VersionConflict,
    /// The server could not be reached, or answered 5xx / 429: try again later.
    Offline(String),
    /// The server refused for a reason the client cannot fix by retrying (4xx).
    Api { status: u16, code: String, message: String },
    /// A downloaded file did not match the digest the server announced.
    DigestMismatch,
    Io(std::io::Error),
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn other(message: impl Into<String>) -> Self { Error::Other(message.into()) }
    /// Worth trying again later without bothering the person.
    pub fn is_transient(&self) -> bool { matches!(self, Error::Offline(_)) }
    /// The sync run should stop at once (retrying every file would only repeat the failure).
    pub fn is_fatal_for_run(&self) -> bool { matches!(self, Error::NotSignedIn | Error::SessionEnded | Error::Offline(_)) }
    /// The text a person should see for this error: the known cases in their language,
    /// everything else in the words the server (or the operating system) gave.
    pub fn describe(&self, lang: &crate::i18n::Lang) -> String {
        match self {
            Error::NotSignedIn => lang.t("err_not_signed_in"),
            Error::SessionEnded => lang.t("err_session_ended"),
            Error::Offline(_) => lang.t("err_offline"),
            Error::DigestMismatch => lang.t("err_digest"),
            other => format!("{other}"),
        }
    }
    /// Short stable code for logs and the activity list.
    pub fn code(&self) -> String {
        match self {
            Error::NotSignedIn => "not_signed_in".into(),
            Error::SessionEnded => "session_ended".into(),
            Error::VersionConflict => "version_conflict".into(),
            Error::Offline(_) => "offline".into(),
            Error::Api { code, status, .. } => if code.is_empty() { format!("http_{status}") } else { code.clone() },
            Error::DigestMismatch => "digest_mismatch".into(),
            Error::Io(e) => format!("io_{:?}", e.kind()).to_lowercase(),
            Error::Other(_) => "error".into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotSignedIn => write!(f, "not signed in"),
            Error::SessionEnded => write!(f, "the sign-in of this computer has ended"),
            Error::VersionConflict => write!(f, "the file changed on the server"),
            Error::Offline(m) => write!(f, "the server is not reachable: {m}"),
            Error::Api { status, code, message } => write!(f, "the server refused ({status} {code}): {message}"),
            Error::DigestMismatch => write!(f, "the downloaded file does not match its checksum"),
            Error::Io(e) => write!(f, "{e}"),
            Error::Other(m) => write!(f, "{m}"),
        }
    }
}
impl std::error::Error for Error {}
impl From<std::io::Error> for Error { fn from(e: std::io::Error) -> Self { Error::Io(e) } }
impl From<rusqlite::Error> for Error { fn from(e: rusqlite::Error) -> Self { Error::Other(format!("local database: {e}")) } }
impl From<serde_json::Error> for Error { fn from(e: serde_json::Error) -> Self { Error::Other(format!("unexpected answer: {e}")) } }
