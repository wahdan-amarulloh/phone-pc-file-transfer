//! The browser family behind a Web Client's Device name (issue #77).
//!
//! The spec names Web Client Devices from the browser and the remote address
//! (`docs/spec.md`, "Device names"). Only the family is parsed: a User-Agent is
//! untrusted input, and no version or platform detail reaches the Host's
//! Devices screen through this path.

/// The browser family named in `user_agent`, for a Device display name.
///
/// Edge and Opera carry Chrome's and Safari's tokens, so they are matched
/// first. An unrecognized agent still gets a name, so a Device is never
/// nameless.
pub(crate) fn browser_family(user_agent: &str) -> &'static str {
    if user_agent.contains("Edg/") {
        "Edge"
    } else if user_agent.contains("OPR/") || user_agent.contains("Opera") {
        "Opera"
    } else if user_agent.contains("Firefox/") {
        "Firefox"
    } else if user_agent.contains("Chrome/") || user_agent.contains("Chromium") {
        "Chrome"
    } else if user_agent.contains("Safari/") {
        "Safari"
    } else {
        "Browser"
    }
}

/// A Web Client's display name: the browser family and its remote address.
pub(crate) fn display_name(user_agent: &str, remote_addr: &str) -> String {
    format!("{} on {}", browser_family(user_agent), remote_addr)
}
