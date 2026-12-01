//! HTTP guard in front of the MCP service: browser origin check and bearer tokens.

use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use mailbrain_core::db::clients::{self, Client};
use mailbrain_core::util::unix_now;
use mailbrain_core::Db;

/// A present `Origin` must be a loopback page (`http://localhost[:port]` or
/// `http://127.0.0.1[:port]`); then the bearer token must belong to a non-revoked client,
/// which goes into the request extensions for the tools. Rejections have an empty body.
pub(crate) async fn guard(State(db): State<Db>, mut req: Request, next: Next) -> Response {
    if let Some(origin) = req.headers().get(header::ORIGIN) {
        if !origin.to_str().is_ok_and(origin_allowed) {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    let Some(token) = bearer(req.headers()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let found = db
        .off_thread(move |db| authenticate(db, &token, unix_now()))
        .await;
    match found {
        Ok(Ok(Some(client))) => {
            req.extensions_mut().insert::<Client>(client);
            next.run(req).await
        }
        Ok(Ok(None)) => StatusCode::UNAUTHORIZED.into_response(),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// The non-revoked client owning `token`; records its use.
fn authenticate(db: &Db, token: &str, now: i64) -> mailbrain_core::Result<Option<Client>> {
    let client = db.read(|c| clients::authenticate(c, token))?;
    if let Some(c) = client.as_ref().filter(|c| clients::touch_due(c, now)) {
        // last-used bookkeeping must not block the request; within 60 s of the last
        // recorded use there is nothing to record, so the writer lock is not taken
        let _ = db.write(|tx| clients::touch(tx, c.id, now));
    }
    Ok(client)
}

/// The token of `Authorization: Bearer <token>` (scheme case-insensitive).
fn bearer(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then(|| token.to_string())
}

fn origin_allowed(origin: &str) -> bool {
    let Some(rest) = origin.strip_prefix("http://") else {
        return false;
    };
    let (host, port) = match rest.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (rest, None),
    };
    (host == "localhost" || host == "127.0.0.1")
        && port.is_none_or(|p| p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_http_origins_pass() {
        for ok in [
            "http://localhost",
            "http://localhost:5173",
            "http://127.0.0.1:1",
        ] {
            assert!(origin_allowed(ok), "{ok}");
        }
        for bad in [
            "https://localhost",
            "http://localhost:",
            "http://localhost:99999",
            "http://localhost:80/x",
            "http://localhost.evil.example",
            "http://evil.example:80",
            "http://[::1]:80",
            "null",
            "",
        ] {
            assert!(!origin_allowed(bad), "{bad}");
        }
    }

    #[test]
    fn a_recently_used_client_does_not_wait_for_the_writer() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("mailbrain.sqlite")).unwrap();
        let (client, token) = db.write(|c| clients::create(c, "agent", 1)).unwrap();
        assert_eq!(
            authenticate(&db, &token, 1000).unwrap().map(|c| c.id),
            Some(client.id)
        );
        // another writer holds the lock for a long time
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let writer_db = db.clone();
        let writer = std::thread::spawn(move || {
            writer_db
                .write(|_| {
                    held_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    Ok(())
                })
                .unwrap();
        });
        held_rx.recv().unwrap();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let auth_db = db.clone();
        std::thread::spawn(move || {
            // used 30 s ago: nothing to record
            done_tx
                .send(authenticate(&auth_db, &token, 1030).unwrap().map(|c| c.id))
                .unwrap();
        });
        let got = done_rx.recv_timeout(std::time::Duration::from_secs(2));
        release_tx.send(()).unwrap();
        writer.join().unwrap();
        assert_eq!(
            got.expect("authenticated without the writer lock"),
            Some(client.id)
        );
        let used = db
            .read(clients::list)
            .unwrap()
            .into_iter()
            .find(|c| c.id == client.id)
            .unwrap()
            .last_used_at;
        assert_eq!(used, Some(1000));
    }

    #[test]
    fn bearer_needs_the_scheme_and_a_token() {
        let mut h = HeaderMap::new();
        assert_eq!(bearer(&h), None);
        h.insert(header::AUTHORIZATION, "Bearer abc".parse().unwrap());
        assert_eq!(bearer(&h).as_deref(), Some("abc"));
        h.insert(header::AUTHORIZATION, "bearer abc".parse().unwrap());
        assert_eq!(bearer(&h).as_deref(), Some("abc"));
        h.insert(header::AUTHORIZATION, "Basic abc".parse().unwrap());
        assert_eq!(bearer(&h), None);
        h.insert(header::AUTHORIZATION, "Bearer ".parse().unwrap());
        assert_eq!(bearer(&h), None);
        h.insert(header::AUTHORIZATION, "abc".parse().unwrap());
        assert_eq!(bearer(&h), None);
    }
}
