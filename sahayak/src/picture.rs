//! Pictures, for models that can see them.

use crate::text::base64;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Anthropic takes 5 MB as the largest, counted after the encoding that makes them a third longer.
const LARGE: usize = 3_700_000;
/// Roughly what one costs. It depends on the size and the model.
pub const TOKENS: usize = 1500;

/// Its type, from how the data starts. These are the four that every provider takes.
fn kind(data: &[u8]) -> Option<&'static str> {
    match data {
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        _ => None,
    }
}

pub fn is_picture(path: &Path) -> bool {
    let end = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    ["png", "jpg", "jpeg", "gif", "webp"].contains(&end.as_str())
}

/// Keeps a copy with the conversation. The model has to get the same one with every request, or its
/// provider would read everything again.
pub fn keep(data: &[u8], dir: &Path) -> Result<PathBuf, String> {
    kind(data).ok_or("this is no PNG, JPEG, GIF or WebP picture")?;
    if data.len() > LARGE {
        let mb = data.len() as f64 / 1e6;
        return Err(format!(
            "the picture has {mb:.1} MB, and the most is 3.7. Make a smaller copy, such as: magick IN -resize 2000x2000 OUT.jpg"
        ));
    }
    let name: String = Sha256::digest(data).iter().take(8).map(|b| format!("{b:02x}")).collect();
    let path = dir.join(format!("picture-{name}"));
    std::fs::write(&path, data).map_err(|e| format!("can't keep the picture: {e}"))?;
    Ok(path)
}

/// The type and the data as providers want them. None if it was deleted.
pub fn load(path: &Path) -> Option<(&'static str, String)> {
    let data = std::fs::read(path).ok()?;
    Some((kind(&data)?, base64(&data)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_pictures_of_a_fair_size() {
        let d = std::env::temp_dir().join(format!("sahayak-pic-{}", crate::sys::new_id()));
        std::fs::create_dir_all(&d).unwrap();
        let path = keep(b"\x89PNG\r\n\x1a\n", &d).unwrap();
        assert_eq!(load(&path), Some(("image/png", "iVBORw0KGgo=".into())));
        assert!(keep(b"hello", &d).is_err());
        assert!(keep(&[&[0xff, 0xd8, 0xff][..], &vec![0; LARGE]].concat(), &d).unwrap_err().contains("3.7"));
        std::fs::remove_dir_all(d).unwrap();
        assert_eq!(load(&path), None);
    }
}
