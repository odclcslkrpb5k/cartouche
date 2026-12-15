//! Files dropped on the window (XDND, docs/plan.md §4.8): the source's `text/uri-list` read as
//! local paths, percent-decoded to bytes and never assumed UTF-8.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt as _;
use std::path::PathBuf;

/// The local files a URI list names, in order, and whether it named anything else (another
/// host, another scheme, a malformed line), which is refused.
pub(crate) fn local_paths(list: &[u8]) -> (Vec<PathBuf>, bool) {
    let mut paths = Vec::new();
    let mut refused = false;
    for line in list.split(|b| *b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        // RFC 2483: a line starting with '#' is a comment.
        if line.is_empty() || line.first() == Some(&b'#') {
            continue;
        }
        match local_path(line) {
            Some(path) => paths.push(path),
            None => refused = true,
        }
    }
    (paths, refused)
}

/// `file:///path` or `file://localhost/path`, percent-decoded.
fn local_path(uri: &[u8]) -> Option<PathBuf> {
    let rest = uri.strip_prefix(b"file://")?;
    let path = rest.strip_prefix(b"localhost").unwrap_or(rest);
    if path.first() != Some(&b'/') {
        return None; // another host
    }
    Some(PathBuf::from(OsString::from_vec(percent_decode(path)?)))
}

/// `%XX` to its byte; a `%` not followed by two hex digits is malformed.
fn percent_decode(text: &[u8]) -> Option<Vec<u8>> {
    let hex = |b: u8| char::from(b).to_digit(16).and_then(|d| u8::try_from(d).ok());
    let mut out = Vec::with_capacity(text.len());
    let mut it = text.iter();
    while let Some(&b) = it.next() {
        if b == b'%' {
            let (hi, lo) = (hex(*it.next()?)?, hex(*it.next()?)?);
            out.push(hi.checked_mul(16)?.checked_add(lo)?);
        } else {
            out.push(b);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::local_paths;
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::PathBuf;

    #[test]
    fn local_files_are_decoded_to_bytes_and_the_rest_refused() {
        let list = b"# from a file manager\r\nfile:///home/me/My%20Photo.jpg\r\nfile://localhost/tmp/a.png\r\nhttps://example.com/b.png\r\nfile://other-host/c.png\r\nfile:///bad%2\r\nfile:///raw%FF.png\r\n";
        let (paths, refused) = local_paths(list);
        assert!(refused, "the web, another host and a malformed line");
        assert_eq!(paths.len(), 3);
        assert_eq!(paths[0], PathBuf::from("/home/me/My Photo.jpg"));
        assert_eq!(paths[1], PathBuf::from("/tmp/a.png"));
        assert_eq!(paths[2].as_os_str().as_bytes(), b"/raw\xff.png", "not UTF-8, kept as bytes");
        assert_eq!(
            local_paths(b"file:///x.png"),
            (vec![PathBuf::from("/x.png")], false),
            "no newline at the end"
        );
        assert_eq!(local_paths(b""), (vec![], false));
    }
}
