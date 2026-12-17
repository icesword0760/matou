mod adapter;
mod config;
pub(crate) mod handoff;
mod interactions;
mod journal;
mod protocol;
mod session;

pub use adapter::AntigravityAdapter;
pub(super) use adapter::quote_goal;
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ConfigOutcome {
    Pending,
    NotSent,
    Rejected,
    Unknown,
    Effective(String),
}
pub(super) use interactions::answer_was_not_written;
pub use protocol::AcpDiagnostic;

// A terminal handoff must validate exactly the endpoint ACP can authenticate.
fn gemini_endpoint(configured: Option<&str>) -> Option<String> {
    let Some(base) = configured.filter(|s| !s.is_empty()) else {
        return Some("Gemini API".into());
    };
    // Never display credentials, arbitrary path fragments or query parameters.
    let url = url::Url::parse(base).ok()?;
    let local = match url.host()? {
        url::Host::Ipv4(v) => v.is_loopback(),
        url::Host::Ipv6(v) => v.is_loopback(),
        url::Host::Domain(name) => name == "localhost",
    };
    if !(url.scheme() == "https" || (url.scheme() == "http" && local))
        || !url.username().is_empty() || url.password().is_some()
        || url.query().is_some() || url.fragment().is_some()
    {
        return None;
    }
    Some(url[url::Position::BeforeHost..url::Position::AfterPort].into())
}
