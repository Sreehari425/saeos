use crate::http::{Body, Headers};

#[test]
fn split_headers_preserve_first_body_bytes() {
    let mut headers = Headers::default();
    let part = b"HTTP/1.0 200 OK\r\nContent-Len";
    assert_eq!(headers.push(part), Ok((part.len(), None)));
    let part = b"gth: 6\r\n\r\nabc";
    let (offset, body) = headers.push(part).unwrap();
    let mut body = body.unwrap();
    assert_eq!(body.consume(&part[offset..]), b"abc");
    assert_eq!(body.eof(), Err("truncated HTTP body"));
    assert_eq!(body.consume(b"def"), b"def");
    assert!(body.complete());
    assert_eq!(body.eof(), Ok(()));
}

#[test]
fn close_delimited_body_and_header_validation() {
    let mut headers = Headers::default();
    let (_, body) = headers.push(b"HTTP/1.0 200 OK\r\n\r\n").unwrap();
    let mut body = body.unwrap();
    assert_eq!(body, Body::UntilEof);
    assert_eq!(body.consume(b"text"), b"text");
    assert_eq!(body.eof(), Ok(()));
    for message in [
        &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n"[..],
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 4\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nInvalid : value\r\n\r\n",
        b"HTTP/1.1 20 OK\r\n\r\n",
    ] {
        assert!(Headers::default().push(message).is_err());
    }
    assert!(Headers::default().push(&[b' '; 8193]).is_err());
}
