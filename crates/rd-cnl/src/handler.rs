use std::convert::Infallible;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Body as _, Incoming};
use hyper::header::{ACCESS_CONTROL_ALLOW_ORIGIN, CONTENT_TYPE, HeaderValue};
use hyper::{Request, Response, StatusCode};
use tokio::sync::mpsc;

use crate::CnlLinks;
use crate::crypt;

const MAX_BODY: usize = 1024 * 1024;
const BODY_READ_TIMEOUT: Duration = Duration::from_secs(10);
const JDCHECK: &str = concat!(
    "jdownloader=true;\r\nvar version='",
    env!("CARGO_PKG_VERSION"),
    "';\r\n"
);
const CROSSDOMAIN: &str = concat!(
    "<?xml version=\"1.0\"?>\r\n",
    "<!DOCTYPE cross-domain-policy SYSTEM \"http://www.macromedia.com/xml/dtds/cross-domain-policy.dtd\">\r\n",
    "<cross-domain-policy>\r\n<allow-access-from domain=\"*\" />\r\n</cross-domain-policy>\r\n"
);

#[derive(Debug, thiserror::Error)]
pub(crate) enum RequestError {
    #[error("request body is larger than 1 MiB")]
    BodyTooLarge,
    #[error("cannot read the request body")]
    Body,
    #[error("the request body did not arrive in time")]
    BodyTimeout,
    #[error("missing field `{0}`")]
    MissingField(&'static str),
    #[error("unsupported jk: only `function f(){{ return '<32 hex digits>'; }}` is accepted")]
    UnsupportedKey,
    #[error("crypted is not valid base64 AES-128-CBC data")]
    InvalidCrypted,
    #[error("DLC containers (addcrypted) are not supported")]
    DlcUnsupported,
    #[error("the request contains no links")]
    NoLinks,
    #[error("links cannot be accepted right now")]
    Unavailable,
}

impl RequestError {
    fn status(&self) -> StatusCode {
        match self {
            Self::BodyTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::BodyTimeout => StatusCode::REQUEST_TIMEOUT,
            Self::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
            _ => StatusCode::BAD_REQUEST,
        }
    }
}

pub(crate) async fn handle(
    request: Request<Incoming>,
    links: mpsc::Sender<CnlLinks>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let response = match request.uri().path() {
        "/jdcheck.js" => reply(StatusCode::OK, "text/javascript", JDCHECK.to_owned()),
        "/crossdomain.xml" => reply(StatusCode::OK, "text/xml", CROSSDOMAIN.to_owned()),
        "/flash" | "/flash/" => text(StatusCode::OK, "JDownloader\r\n".to_owned()),
        "/flash/add" | "/flash/addcrypted" | "/flash/addcrypted2" => {
            match add(request, &links).await {
                Ok(()) => text(StatusCode::OK, "success\r\n".to_owned()),
                Err(error) => text(error.status(), format!("failed {error}\r\n")),
            }
        }
        _ => text(StatusCode::NOT_FOUND, "not found\r\n".to_owned()),
    };
    Ok(response)
}

async fn add(
    request: Request<Incoming>,
    links: &mpsc::Sender<CnlLinks>,
) -> Result<(), RequestError> {
    let path = request.uri().path().to_owned();
    let form = read_form(request).await?;
    let field = |name: &str| {
        form.iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
            .filter(|value| !value.trim().is_empty())
    };
    let urls = match path.as_str() {
        "/flash/add" => field("urls")
            .ok_or(RequestError::MissingField("urls"))?
            .to_owned(),
        "/flash/addcrypted2" => {
            let jk = field("jk").ok_or(RequestError::MissingField("jk"))?;
            let crypted = field("crypted").ok_or(RequestError::MissingField("crypted"))?;
            crypt::decrypt(crypted, crypt::key_from_jk(jk)?)?
        }
        _ => return Err(RequestError::DlcUnsupported),
    };
    let received = CnlLinks {
        urls: lines(&urls),
        package: field("package").map(|value| value.trim().to_owned()),
        passwords: field("passwords").map(lines).unwrap_or_default(),
        source: field("source").map(|value| value.trim().to_owned()),
    };
    if received.urls.is_empty() {
        return Err(RequestError::NoLinks);
    }
    // Never wait for the receiver: a full channel must not keep connections open.
    links
        .try_send(received)
        .map_err(|_| RequestError::Unavailable)
}

/// Fields from the query string and the form body; CNL clients use both.
async fn read_form(request: Request<Incoming>) -> Result<Vec<(String, String)>, RequestError> {
    let query = request.uri().query().unwrap_or_default().to_owned();
    // Limited only counts bytes as they arrive; reject a too-large Content-Length before reading.
    if request.body().size_hint().lower() > MAX_BODY as u64 {
        return Err(RequestError::BodyTooLarge);
    }
    let body = Limited::new(request.into_body(), MAX_BODY).collect();
    let body = tokio::time::timeout(BODY_READ_TIMEOUT, body)
        .await
        .map_err(|_| RequestError::BodyTimeout)?
        .map_err(|error| match error.downcast_ref::<LengthLimitError>() {
            Some(_) => RequestError::BodyTooLarge,
            None => RequestError::Body,
        })?
        .to_bytes();
    Ok(form_urlencoded::parse(query.as_bytes())
        .chain(form_urlencoded::parse(&body))
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect())
}

fn lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

fn text(status: StatusCode, body: String) -> Response<Full<Bytes>> {
    reply(status, "text/plain; charset=utf-8", body)
}

fn reply(status: StatusCode, content_type: &'static str, body: String) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::from(body)));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    // CNL scripts on any site read the reply; it never carries more than success/failure.
    headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    response
}
