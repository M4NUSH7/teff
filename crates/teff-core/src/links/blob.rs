//! The hash git gives a content.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// The object format of a repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectFormat {
    Sha1,
    Sha256,
}

/// `extensions.objectformat` of the repository at `root`; SHA-1 without one.
pub fn object_format(root: &Path) -> ObjectFormat {
    let Some(dir) = git_dir(root) else { return ObjectFormat::Sha1 };
    let common = match std::fs::read_to_string(dir.join("commondir")) {
        Ok(path) => dir.join(path.trim()),
        Err(_) => dir,
    };
    let Ok(config) = std::fs::read_to_string(common.join("config")) else { return ObjectFormat::Sha1 };
    config_format(&config)
}

fn git_dir(root: &Path) -> Option<PathBuf> {
    let dot_git = root.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    let link = std::fs::read_to_string(dot_git).ok()?;
    let path = link.trim().strip_prefix("gitdir:")?.trim();
    Some(root.join(path))
}

fn config_format(config: &str) -> ObjectFormat {
    let mut extensions = false;
    for line in config.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            extensions = line.eq_ignore_ascii_case("[extensions]");
            continue;
        }
        if !extensions {
            continue;
        }
        if let Some((key, value)) = line.split_once('=')
            && key.trim().eq_ignore_ascii_case("objectformat")
            && value.trim().eq_ignore_ascii_case("sha256")
        {
            return ObjectFormat::Sha256;
        }
    }
    ObjectFormat::Sha1
}

/// `git hash-object` of `bytes`, as lower-case hex.
pub fn blob_of(bytes: &[u8], format: ObjectFormat) -> String {
    let mut content = format!("blob {}\0", bytes.len()).into_bytes();
    content.extend_from_slice(bytes);
    match format {
        ObjectFormat::Sha1 => sha1_hex(&content),
        ObjectFormat::Sha256 => crate::hexid::hex(&Sha256::digest(&content)),
    }
}

fn sha1_hex(data: &[u8]) -> String {
    let mut h: [u32; 5] = [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476, 0xc3d2_e1f0];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let mut v = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((v[1] & v[2]) | (!v[1] & v[3]), 0x5a82_7999_u32),
                20..=39 => (v[1] ^ v[2] ^ v[3], 0x6ed9_eba1_u32),
                40..=59 => ((v[1] & v[2]) | (v[1] & v[3]) | (v[2] & v[3]), 0x8f1b_bcdc_u32),
                _ => (v[1] ^ v[2] ^ v[3], 0xca62_c1d6_u32),
            };
            let temp = v[0].rotate_left(5).wrapping_add(f).wrapping_add(v[4]).wrapping_add(k).wrapping_add(wi);
            v[4] = v[3];
            v[3] = v[2];
            v[2] = v[1].rotate_left(30);
            v[1] = v[0];
            v[0] = temp;
        }
        for (slot, value) in h.iter_mut().zip(v) {
            *slot = slot.wrapping_add(value);
        }
    }
    let mut out = [0u8; 20];
    for (chunk, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(h) {
        chunk.copy_from_slice(&word.to_be_bytes());
    }
    crate::hexid::hex(&out)
}
