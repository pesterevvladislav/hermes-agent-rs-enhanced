//! The HTTP/1.1 side of the small built-in servers (webhook, API server):
//! one request per connection.

use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const MAX_HEAD: usize = 64 * 1024;
const MAX_BODY: usize = 1024 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(30);

const BAD_REQUEST: &str = "400 Bad Request";

pub(crate) struct Request {
    pub method: String,
    pub path: String,
    head: String,
    pub body: Vec<u8>,
}

impl Request {
    /// The value of the header `name`, in any letter case.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().skip(1).find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name).then(|| value.trim())
        })
    }
}

/// Reads the head and then `Content-Length` bytes of body. `Err` is the status
/// to answer with.
pub(crate) async fn read_request<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<Request, &'static str> {
    tokio::time::timeout(READ_TIMEOUT, read(reader))
        .await
        .unwrap_or(Err("408 Request Timeout"))
}

async fn read_more<R: AsyncRead + Unpin>(
    reader: &mut R,
    data: &mut Vec<u8>,
) -> Result<(), &'static str> {
    data.reserve(8 * 1024);
    match reader.read_buf(data).await {
        Ok(0) | Err(_) => Err(BAD_REQUEST),
        Ok(_) => Ok(()),
    }
}

async fn read<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Request, &'static str> {
    let mut data = Vec::new();
    let head_end = loop {
        if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break end;
        }
        if data.len() > MAX_HEAD {
            return Err("431 Request Header Fields Too Large");
        }
        read_more(reader, &mut data).await?;
    };
    let body = data.split_off(head_end + 4);
    let head = String::from_utf8_lossy(&data[..head_end]).into_owned();
    let mut first_line = head.lines().next().unwrap_or_default().split_whitespace();
    let (Some(method), Some(path)) = (first_line.next(), first_line.next()) else {
        return Err(BAD_REQUEST);
    };
    let mut request = Request {
        method: method.to_string(),
        path: path.to_string(),
        head,
        body,
    };
    if request.header("transfer-encoding").is_some() {
        return Err("411 Length Required");
    }
    let length = match request.header("content-length") {
        Some(value) => value.parse::<usize>().map_err(|_| BAD_REQUEST)?,
        None => 0,
    };
    if length > MAX_BODY {
        return Err("413 Payload Too Large");
    }
    while request.body.len() < length {
        read_more(reader, &mut request.body).await?;
    }
    request.body.truncate(length);
    Ok(request)
}

/// Sends a JSON answer with the given status, for example `200 OK`.
pub(crate) async fn respond<W: AsyncWrite + Unpin>(
    writer: &mut W,
    status: &str,
    body: &serde_json::Value,
) -> std::io::Result<()> {
    let body = body.to_string();
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    writer.write_all(response.as_bytes()).await?;
    writer.shutdown().await
}
