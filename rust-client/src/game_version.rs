//! Reads Master Duel's version, to warn when a Steam update has moved it past
//! what YgoMaster supports.
//!
//! The version is a Unity player setting stored near the start of
//! `data.unity3d`, an LZ4-compressed UnityFS bundle. Only the header and the
//! first block are read, not the whole 100+ MB file.

use crate::manifest::version_numbers;

use std::{
    cmp::Ordering,
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::Path,
};

/// Sanity limit on sizes read from the file.
const MAX_BLOCK: u32 = 16 * 1024 * 1024;

const COMPRESSION_MASK: u32 = 0x3f;
const BLOCKS_INFO_AT_END: u32 = 0x80;
const PADDING_BEFORE_BLOCKS: u32 = 0x200;

/// `None` when the version cannot be determined, which is never an error: a
/// changed file format must not stop anyone from playing.
pub fn game_version(game_path: &Path) -> Option<String> {
    let file = File::open(game_path.join("masterduel_Data").join("data.unity3d")).ok()?;

    find_version(&first_block(&mut BufReader::new(file))?)
}

pub fn compatibility_warning(game: &str, supported: &str) -> Option<String> {
    match version_numbers(game).cmp(&version_numbers(supported)) {
        Ordering::Equal => None,
        Ordering::Greater => Some(format!(
            "Master Duel updated to {game}, but your YgoMaster supports {supported}. \
             It may not start until YgoMaster is updated."
        )),
        Ordering::Less => Some(format!(
            "Your YgoMaster needs Master Duel {supported}, but {game} is installed. \
             Update the game in Steam."
        )),
    }
}

fn first_block(input: &mut (impl BufRead + Seek)) -> Option<Vec<u8>> {
    if read_text(input)? != b"UnityFS" {
        return None;
    }

    let _format = read_u32(input)?;
    let _player = read_text(input)?;
    let _engine = read_text(input)?;

    let mut size = [0; 8];
    input.read_exact(&mut size).ok()?;

    let compressed = read_u32(input)?;
    let uncompressed = read_u32(input)?;
    let flags = read_u32(input)?;

    // Other layouts are possible, but Master Duel does not use them.
    if flags & BLOCKS_INFO_AT_END != 0 {
        return None;
    }

    align(input)?;
    let info = read_block(input, compressed, uncompressed, flags)?;

    if flags & PADDING_BEFORE_BLOCKS != 0 {
        align(input)?;
    }

    // A 16-byte hash and the block count come before the first block.
    let mut info = info.get(20..)?;
    let uncompressed = read_u32(&mut info)?;
    let compressed = read_u32(&mut info)?;
    let mut flags = [0; 2];
    info.read_exact(&mut flags).ok()?;

    read_block(
        input,
        compressed,
        uncompressed,
        u16::from_be_bytes(flags).into(),
    )
}

fn read_block(
    input: &mut impl Read,
    compressed: u32,
    uncompressed: u32,
    flags: u32,
) -> Option<Vec<u8>> {
    if compressed > MAX_BLOCK || uncompressed > MAX_BLOCK {
        return None;
    }

    let mut data = vec![0; compressed as usize];
    input.read_exact(&mut data).ok()?;

    match flags & COMPRESSION_MASK {
        0 => Some(data),
        // LZ4 and LZ4HC share one format.
        2 | 3 => lz4_flex::block::decompress(&data, uncompressed as usize).ok(),
        _ => None,
    }
}

/// Finds the first length-prefixed `x.y.z` string after the product name.
fn find_version(block: &[u8]) -> Option<String> {
    let product = b"masterduel";
    let start = block
        .windows(product.len())
        .position(|window| window == product)?
        + product.len();

    let settings = &block[start..];

    (0..settings.len()).find_map(|index| {
        let rest = &settings[index..];
        let length = u32::from_le_bytes(rest.get(..4)?.try_into().ok()?) as usize;

        if !(5..=12).contains(&length) {
            return None;
        }

        let text = std::str::from_utf8(rest.get(4..4 + length)?).ok()?;
        let parts: Vec<_> = text.split('.').collect();

        // Engine versions such as 6000.3.18f1 are not purely numeric.
        let numeric = parts.len() == 3
            && parts.iter().all(|part| {
                !part.is_empty() && part.bytes().all(|character| character.is_ascii_digit())
            });

        numeric.then(|| text.to_owned())
    })
}

fn read_u32(input: &mut impl Read) -> Option<u32> {
    let mut bytes = [0; 4];
    input.read_exact(&mut bytes).ok()?;
    Some(u32::from_be_bytes(bytes))
}

/// Reads a NUL-terminated string from the header.
fn read_text(input: &mut impl BufRead) -> Option<Vec<u8>> {
    let mut text = Vec::new();
    input.take(64).read_until(0, &mut text).ok()?;
    (text.pop() == Some(0)).then_some(text)
}

fn align(input: &mut impl Seek) -> Option<()> {
    let position = input.stream_position().ok()?.next_multiple_of(16);
    input.seek(SeekFrom::Start(position)).ok()?;
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn bundle(settings: &[u8]) -> Vec<u8> {
        let block = lz4_flex::block::compress(settings);

        let mut info = vec![0; 16];
        info.extend(1_u32.to_be_bytes());
        info.extend((settings.len() as u32).to_be_bytes());
        info.extend((block.len() as u32).to_be_bytes());
        info.extend(2_u16.to_be_bytes());
        let packed = lz4_flex::block::compress(&info);

        let mut file = b"UnityFS\0\0\0\0\x085.x.x\x006000.3.18f1\0".to_vec();
        file.extend(0_u64.to_be_bytes());
        file.extend((packed.len() as u32).to_be_bytes());
        file.extend((info.len() as u32).to_be_bytes());
        file.extend(0x243_u32.to_be_bytes());
        file.resize(file.len().next_multiple_of(16), 0);
        file.extend(packed);
        file.resize(file.len().next_multiple_of(16), 0);
        file.extend(block);
        file
    }

    #[test]
    fn reads_the_version_from_a_bundle() {
        let settings =
            b"\x0b\0\0\x006000.3.18f1\0masterduel\0\0\x03\0\0\x001.0\0\x05\0\0\x002.9.0\0\0\0\0";
        let block = first_block(&mut Cursor::new(bundle(settings))).unwrap();

        assert_eq!(find_version(&block).as_deref(), Some("2.9.0"));
    }

    #[test]
    fn damaged_files_are_unknown_rather_than_a_crash() {
        let good = bundle(b"masterduel\0\0\x05\0\0\x002.9.0\0\0\0");

        for length in 0..good.len() {
            let _ = first_block(&mut Cursor::new(&good[..length]));
        }

        for index in 0..good.len() {
            let mut bad = good.clone();
            bad[index] ^= 0xff;
            let _ = first_block(&mut Cursor::new(bad)).map(|block| find_version(&block));
        }
    }

    #[test]
    fn warns_only_when_versions_differ() {
        assert_eq!(compatibility_warning("2.9.0", "2.9.0"), None);
        assert!(
            compatibility_warning("2.10.0", "2.9.0")
                .unwrap()
                .contains("updated")
        );
        assert!(
            compatibility_warning("2.8.1", "2.9.0")
                .unwrap()
                .contains("Steam")
        );
    }

    /// `YGO_GAME_PATH=... cargo test -- --ignored`
    #[test]
    #[ignore = "needs an installed game"]
    fn reads_the_installed_game() {
        let path = std::env::var("YGO_GAME_PATH").unwrap();
        let version = game_version(Path::new(&path));

        println!("Master Duel {version:?}");
        assert!(version.is_some());
    }
}
