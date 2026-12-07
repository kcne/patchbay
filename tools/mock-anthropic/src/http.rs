//! The little HTTP/1.1 the mock needs: a request with a `Content-Length` or
//! chunked body, and a response with a `Content-Length`, on a connection that
//! stays open.

use std::io;

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The largest body read. A bigger size is refused before anything is
/// allocated, so a bogus one can't abort the process.
const MOST_BODY: usize = 64 * 1024 * 1024;

/// A request, its query string left off the path.
#[derive(Debug)]
pub(crate) struct Request {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) body: Vec<u8>,
}

#[derive(Debug)]
pub(crate) struct Response {
    pub(crate) status: u16,
    pub(crate) content_type: &'static str,
    pub(crate) body: String,
}

/// The connection's next request; `None` once the client has closed it.
pub(crate) async fn read_request(
    from: &mut (impl AsyncBufRead + Unpin),
) -> io::Result<Option<Request>> {
    let Some(first) = read_line(from).await? else {
        return Ok(None);
    };
    let mut words = first.split_whitespace();
    let (Some(method), Some(target)) = (words.next(), words.next()) else {
        return Err(invalid(format!("not a request line: {first}")));
    };
    let path = target.split('?').next().unwrap_or(target);

    let (mut length, mut chunked) = (0, false);
    loop {
        let header = next_line(from).await?;
        if header.is_empty() {
            break;
        }
        let Some((name, value)) = header.split_once(':') else {
            continue;
        };
        if name.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse().map_err(invalid)?;
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            chunked = value.to_ascii_lowercase().contains("chunked");
        }
    }
    let body = if chunked {
        read_chunks(from).await?
    } else {
        read_exactly(from, length, length).await?
    };
    Ok(Some(Request {
        method: method.to_string(),
        path: path.to_string(),
        body,
    }))
}

pub(crate) async fn write_response(
    to: &mut (impl AsyncWrite + Unpin),
    response: &Response,
) -> io::Result<()> {
    let Response {
        status,
        content_type,
        body,
    } = response;
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        _ => "Bad Request",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    to.write_all(head.as_bytes()).await?;
    to.write_all(body.as_bytes()).await?;
    to.flush().await
}

/// A chunked body: each chunk's size in hex, its bytes and a blank line, until
/// a chunk of size 0 and the trailers after it.
async fn read_chunks(from: &mut (impl AsyncBufRead + Unpin)) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let line = next_line(from).await?;
        let size = line.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size, 16).map_err(invalid)?;
        if size == 0 {
            break;
        }
        body.extend(read_exactly(from, body.len().saturating_add(size), size).await?);
        next_line(from).await?;
    }
    while !next_line(from).await?.is_empty() {}
    Ok(body)
}

/// `length` bytes, refused when `whole`, the body they end, is over the cap.
async fn read_exactly(
    from: &mut (impl AsyncBufRead + Unpin),
    whole: usize,
    length: usize,
) -> io::Result<Vec<u8>> {
    if whole > MOST_BODY {
        return Err(invalid(format!(
            "a body of {whole} bytes is over {MOST_BODY}"
        )));
    }
    let mut bytes = vec![0; length];
    from.read_exact(&mut bytes).await?;
    Ok(bytes)
}

/// The next line without its ending; `None` at the end of the connection.
async fn read_line(from: &mut (impl AsyncBufRead + Unpin)) -> io::Result<Option<String>> {
    let mut line = String::new();
    if from.read_line(&mut line).await? == 0 {
        return Ok(None);
    }
    Ok(Some(line.trim_end_matches(['\r', '\n']).to_string()))
}

/// A line inside a request, where the connection must not end.
async fn next_line(from: &mut (impl AsyncBufRead + Unpin)) -> io::Result<String> {
    read_line(from)
        .await?
        .ok_or_else(|| io::ErrorKind::UnexpectedEof.into())
}

fn invalid(error: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}
