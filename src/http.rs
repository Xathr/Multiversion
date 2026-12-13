//! HTTP GET over wasi:http (0.3), for the update check and the Mojang session check.

use wasip3::http::client;
use wasip3::http::types::{ErrorCode, Fields, Method, Request, RequestOptions, Response, Scheme};
use wasip3::wit_bindgen::StreamResult;

/// What was asked: where, with which headers, and how long to wait.
pub struct Get<'a> {
    pub https: bool,
    pub authority: &'a str,
    pub path: &'a str,
    pub headers: &'a [(&'a str, &'a str)],
    pub max_bytes: usize,
    pub connect_timeout_ns: u64,
    pub response_timeout_ns: u64,
}

/// The answer: its status, where it points to if it redirects, and its body.
pub struct Reply {
    pub status: u16,
    pub location: Option<String>,
    pub body: Vec<u8>,
}

fn explain(host: &str, e: &ErrorCode) -> String {
    match e {
        ErrorCode::HttpRequestDenied => "the http.outbound permission is not granted".to_string(),
        e => format!("{host} ({e:?})"),
    }
}

/// Makes the request and reads the whole body (a redirect's body is not read).
pub async fn get(req: Get<'_>) -> Result<Reply, String> {
    let list: Vec<(String, Vec<u8>)> = req.headers.iter().map(|(n, v)| ((*n).to_string(), v.as_bytes().to_vec())).collect();
    let headers = Fields::from_list(&list).map_err(|e| format!("headers: {e:?}"))?;
    let options = RequestOptions::new();
    let _ = options.set_connect_timeout(Some(req.connect_timeout_ns));
    let _ = options.set_first_byte_timeout(Some(req.response_timeout_ns));
    let _ = options.set_between_bytes_timeout(Some(req.response_timeout_ns));
    let (_trailers_tx, trailers_rx) = wasip3::wit_future::new(|| Ok(None));
    let (request, _sent) = Request::new(headers, None, trailers_rx, Some(options));
    let bad = |what: &str| format!("could not build the request ({what})");
    request.set_method(&Method::Get).map_err(|()| bad("method"))?;
    request.set_scheme(Some(&if req.https { Scheme::Https } else { Scheme::Http })).map_err(|()| bad("scheme"))?;
    request.set_authority(Some(req.authority)).map_err(|()| bad("authority"))?;
    request.set_path_with_query(Some(req.path)).map_err(|()| bad("path"))?;
    let response = client::send(request).await.map_err(|e| explain(req.authority, &e))?;
    let status = response.get_status_code();
    let location = response.get_headers().get("location").into_iter().next().map(|v| String::from_utf8_lossy(&v).into_owned());
    if matches!(status, 301 | 302 | 303 | 307 | 308) {
        return Ok(Reply { status, location, body: Vec::new() });
    }
    let (_done_tx, done_rx) = wasip3::wit_future::new(|| Ok(()));
    let (mut body, _trailers) = Response::consume_body(response, done_rx);
    let mut bytes = Vec::new();
    let mut buf = Vec::with_capacity(1 << 16);
    loop {
        let (result, got) = body.read(buf).await;
        buf = got;
        match result {
            StreamResult::Complete(_) => {
                bytes.extend_from_slice(&buf);
                buf.clear();
                if bytes.len() > req.max_bytes {
                    return Err(format!("reply from {} is larger than {} bytes", req.authority, req.max_bytes));
                }
            }
            _ => break,
        }
    }
    Ok(Reply { status, location, body: bytes })
}
