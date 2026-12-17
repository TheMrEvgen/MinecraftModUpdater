//! Хеши файлов (SHA-1 для поиска на Modrinth, SHA-512 для проверки скачанного).

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use sha1::{Digest, Sha1};
use sha2::{Sha256, Sha512};

fn digest<D: Digest>(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = D::new();
    let mut buf = vec![0u8; 128 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

pub fn sha1(path: &Path) -> io::Result<String> {
    digest::<Sha1>(path)
}

pub fn sha512(path: &Path) -> io::Result<String> {
    digest::<Sha512>(path)
}

/// SHA-256 (файлы выпусков GitHub).
pub fn sha256(path: &Path) -> io::Result<String> {
    digest::<Sha256>(path)
}

/// Совпадает ли файл с ожидаемыми хешами. Проверяется самый надёжный из известных (sha512, иначе sha1);
/// без хешей файл считается верным — так же, как в Python-версии.
pub fn verify(path: &Path, expected: &HashMap<String, String>) -> io::Result<bool> {
    if let Some(want) = expected.get("sha512") {
        return Ok(sha512(path)?.eq_ignore_ascii_case(want));
    }
    if let Some(want) = expected.get("sha256") {
        return Ok(sha256(path)?.eq_ignore_ascii_case(want));
    }
    if let Some(want) = expected.get("sha1") {
        return Ok(sha1(path)?.eq_ignore_ascii_case(want));
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_hashes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, b"abc").unwrap();
        assert_eq!(sha1(&path).unwrap(), "a9993e364706816aba3e25717850c26c9cd0d89d");
        let mut expected = HashMap::new();
        expected.insert("sha1".to_string(), "A9993E364706816ABA3E25717850C26C9CD0D89D".to_string());
        assert!(verify(&path, &expected).unwrap());
        expected.insert("sha512".to_string(), "00".to_string());
        assert!(!verify(&path, &expected).unwrap());
    }
}
