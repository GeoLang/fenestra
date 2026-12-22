use crate::AppState;
use axum::extract::{Extension, Request, State};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, VARY, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

#[derive(Clone, Debug)]
pub enum Caller {
    Anonymous,
    Bearer(HeaderValue),
}

struct UnreadableCredential;

impl Caller {
    fn from_headers(headers: &HeaderMap) -> Result<Self, UnreadableCredential> {
        let mut values = headers.get_all(AUTHORIZATION).iter();
        let Some(value) = values.next() else {
            return Ok(Self::Anonymous);
        };
        if values.next().is_some() {
            return Err(UnreadableCredential);
        }
        let (scheme, credential) = value
            .to_str()
            .ok()
            .and_then(|value| value.split_once(' '))
            .ok_or(UnreadableCredential)?;
        let token = match scheme.to_ascii_lowercase().as_str() {
            "bearer" => credential.to_string(),
            "basic" => basic_password(credential).ok_or(UnreadableCredential)?,
            _ => return Err(UnreadableCredential),
        };
        if token.trim().is_empty() {
            return Err(UnreadableCredential);
        }
        let mut bearer =
            HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| UnreadableCredential)?;
        bearer.set_sensitive(true);
        Ok(Self::Bearer(bearer))
    }
}

fn basic_password(credential: &str) -> Option<String> {
    let decoded = String::from_utf8(STANDARD.decode(credential.trim()).ok()?).ok()?;
    let (_, password) = decoded.split_once(':')?;
    Some(password.to_string())
}

pub async fn read_caller(mut request: Request, next: Next) -> Response {
    // browsers open a password dialog on a Basic challenge
    let challenge = match request.headers().get(AUTHORIZATION) {
        Some(value) if !value.as_bytes().to_ascii_lowercase().starts_with(b"basic") => "Bearer",
        _ => "Basic realm=\"fenestra\", charset=\"UTF-8\"",
    };
    let has_credential = request.headers().contains_key(AUTHORIZATION);
    let mut response = match Caller::from_headers(request.headers()) {
        Ok(caller) => {
            if let Caller::Bearer(bearer) = &caller {
                request.headers_mut().insert(AUTHORIZATION, bearer.clone());
            }
            request.extensions_mut().insert(caller);
            next.run(request).await
        }
        Err(UnreadableCredential) => StatusCode::UNAUTHORIZED.into_response(),
    };
    let is_unauthorized = response.status() == StatusCode::UNAUTHORIZED;
    let headers = response.headers_mut();
    headers.append(VARY, HeaderValue::from_name(AUTHORIZATION));
    if has_credential {
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    }
    if is_unauthorized {
        headers.insert(WWW_AUTHENTICATE, HeaderValue::from_static(challenge));
    }
    response
}

pub async fn refuse_bad_token(
    State(state): State<AppState>,
    Extension(caller): Extension<Caller>,
    request: Request,
    next: Next,
) -> Response {
    if matches!(caller, Caller::Bearer(_)) {
        match state.source.accepts_token_of(&caller).await {
            Ok(true) => {}
            Ok(false) => {
                return (StatusCode::UNAUTHORIZED, "invalid or expired token").into_response();
            }
            Err(error) => return (StatusCode::BAD_GATEWAY, error.to_string()).into_response(),
        }
    }
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_does_not_print_the_token() {
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, "Bearer ptk_secret".parse().unwrap());
        let Ok(caller) = Caller::from_headers(&headers) else {
            panic!("a bearer token is readable");
        };
        assert!(!format!("{caller:?}").contains("ptk_secret"));
    }
}
