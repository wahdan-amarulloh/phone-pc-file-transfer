//! Hand-rolled cookie parsing and building for the Session cookie
//! (issue #77): `host_session=<token>; Path=/; HttpOnly; SameSite=Lax`
//! exactly as `docs/host-api.md` §1 specifies — no `Max-Age`, no `Secure`.

use axum::http::{header, HeaderMap};

/// The Session cookie's name.
pub(crate) const NAME: &str = "host_session";

/// The `Set-Cookie` value that mints a new Session cookie for `token`.
pub(crate) fn session_cookie(token: &str) -> String {
    format!("{NAME}={token}; Path=/; HttpOnly; SameSite=Lax")
}

/// The `Set-Cookie` value that clears a Session cookie.
pub(crate) fn clear_cookie() -> String {
    format!("{NAME}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0")
}

/// The value of the `host_session` cookie in `headers`, if present.
///
/// Reqwest and browsers may combine several cookies into one `Cookie` header,
/// so each header is split on `;` and the name is matched case-sensitively.
pub(crate) fn session_token(headers: &HeaderMap) -> Option<String> {
    for value in headers.get_all(header::COOKIE) {
        let Ok(value) = value.to_str() else {
            continue;
        };
        for pair in value.split(';') {
            if let Some((name, token)) = pair.split_once('=') {
                if name.trim() == NAME {
                    return Some(token.trim().to_string());
                }
            }
        }
    }
    None
}
