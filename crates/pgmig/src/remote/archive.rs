//! Reading a tar archive, plain or gzipped, in memory.

use std::io::{self, Read};

use super::Files;

/// The most an archive may unpack to: a small file can unpack to any size.
const MAX_UNPACKED: u64 = 1 << 30;

const GZIP: &[u8] = &[0x1f, 0x8b];
const ZSTD: &[u8] = &[0x28, 0xb5, 0x2f, 0xfd];

/// Whether `bytes` start as an archive does, supported or not.
pub(super) fn is_archive(bytes: &[u8]) -> bool {
    bytes.starts_with(GZIP) || bytes.starts_with(ZSTD) || is_tar(bytes)
}

fn is_tar(bytes: &[u8]) -> bool {
    bytes.get(257..262) == Some(b"ustar")
}

/// Add the files `files` wants from the archive `bytes`.
pub(super) fn read(bytes: &[u8], files: &mut Files) -> Result<(), String> {
    read_limited(bytes, files, MAX_UNPACKED)
}

fn read_limited(bytes: &[u8], files: &mut Files, max: u64) -> Result<(), String> {
    let result = if bytes.starts_with(GZIP) {
        unpack(Limited { inner: flate2::read::MultiGzDecoder::new(bytes), left: max }, files)
    } else if bytes.starts_with(ZSTD) {
        return Err("it is compressed with zstd, which is not supported: use a .tar.gz or .tar archive".into());
    } else if is_tar(bytes) {
        unpack(Limited { inner: bytes, left: max }, files)
    } else {
        return Err("it is not a .tar.gz or .tar archive".into());
    };
    result.map_err(|e| format!("reading the archive: {e}"))
}

fn unpack(reader: impl Read, files: &mut Files) -> io::Result<()> {
    let mut archive = tar::Archive::new(reader);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
        if entry.header().entry_type().is_dir() {
            continue;
        }
        let Some(name) = files.wants(&path) else { continue };
        if !entry.header().entry_type().is_file() {
            return Err(io::Error::other(format!("{path} is a link or a special file, not a regular file")));
        }
        let mut data = Vec::new();
        entry.read_to_end(&mut data)?;
        if data.len() as u64 != entry.size() {
            return Err(io::Error::other(format!("it ends in the middle of {path}")));
        }
        files.insert(name, data);
    }
    // The end of the stream holds gzip's checksum, which the entries alone do not reach.
    io::copy(&mut archive.into_inner(), &mut io::sink())?;
    Ok(())
}

/// A reader that fails, rather than ends, after `left` bytes.
struct Limited<R> {
    inner: R,
    left: u64,
}

impl<R: Read> Read for Limited<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.left = self.left.checked_sub(n as u64).ok_or_else(|| io::Error::other("it is too large"))?;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    fn tar(entries: &[(&str, &str)]) -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        for (path, text) in entries {
            let mut h = tar::Header::new_gnu();
            h.set_size(text.len() as u64);
            h.set_mode(0o644);
            b.append_data(&mut h, path, text.as_bytes()).expect("append");
        }
        b.into_inner().expect("tar")
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        e.write_all(bytes).expect("gzip");
        e.finish().expect("gzip")
    }

    fn names(bytes: &[u8]) -> Result<Vec<String>, String> {
        let mut files = Files::new("m");
        read(bytes, &mut files)?;
        Ok(files.found.into_keys().collect())
    }

    #[test]
    fn plain_and_gzipped() {
        let long = format!("m/1_{}.sql", "x".repeat(150));
        let t = tar(&[("m/2_b.sql", "b"), ("other/1_a.sql", "a"), (&long, "c")]);
        let want = vec![long[2..].to_owned(), "2_b.sql".to_owned()];
        assert_eq!(names(&t).expect("tar"), want);
        assert_eq!(names(&gzip(&t)).expect("gzip"), want);
    }

    #[test]
    fn a_link_is_refused() {
        let mut b = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Symlink);
        h.set_size(0);
        b.append_link(&mut h, "m/1_a.sql", "/etc/passwd").expect("link");
        let e = names(&b.into_inner().expect("tar")).expect_err("link");
        assert!(e.contains("m/1_a.sql is a link"), "{e}");
    }

    #[test]
    fn damaged_archives() {
        let t = tar(&[("m/1_a.sql", &"x".repeat(5000))]);
        assert!(names(&t[..2000]).expect_err("cut").contains("ends in the middle"));
        let mut z = gzip(&t);
        assert!(names(&z[..z.len() - 9]).is_err());
        // The stored checksum: only reading to the end finds it wrong.
        let crc = z.len() - 8;
        z[crc] ^= 1;
        assert!(names(&z).is_err());
        assert!(names(b"<html>").expect_err("html").contains("not a .tar.gz"));
        assert!(names(&[0x28, 0xb5, 0x2f, 0xfd, 0]).expect_err("zstd").contains("zstd"));
    }

    #[test]
    fn a_limit_is_an_error_not_an_end() {
        let t = tar(&[("m/1_a.sql", "a"), ("m/2_b.sql", "b")]);
        let e = read_limited(&gzip(&t), &mut Files::new("m"), 1024).expect_err("limit");
        assert!(e.contains("too large"), "{e}");
    }
}
