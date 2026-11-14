//! A minimal ZIP container, written from the PKWARE application note (APPNOTE.TXT): stored
//! entries only, no compression, no ZIP64, no encryption. The reader treats every byte as hostile:
//! offsets and sizes are checked against the file, checksums are verified, and an entry whose name
//! could leave the folder it is unpacked into (`..`, an absolute path, a drive letter, a
//! backslash) makes the whole archive an error.

use crate::Error;

const LOCAL: u64 = 0x0403_4b50;
const CENTRAL: u64 = 0x0201_4b50;
const END: u64 = 0x0605_4b50;

const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let (mut c, mut bit) = (i as u32, 0);
        while bit < 8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            bit += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

/// CRC-32 as ZIP, gzip and PNG use it (reflected polynomial 0xEDB88320).
pub fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |c, &byte| CRC_TABLE[usize::from(c as u8 ^ byte)] ^ (c >> 8))
}

/// Writes `(name, bytes)` entries, uncompressed. Names use `/` and are stored as UTF-8.
pub fn write(entries: &[(impl AsRef<str>, impl AsRef<[u8]>)]) -> Result<Vec<u8>, Error> {
    fn fit<T: TryFrom<usize>>(v: usize) -> Result<T, Error> {
        T::try_from(v).map_err(|_| Error::Zip("too much data for a ZIP file (4 GB, 65535 entries)".into()))
    }
    let (mut out, mut central) = (Vec::new(), Vec::new());
    for (name, data) in entries {
        let (name, data) = (name.as_ref().as_bytes(), data.as_ref());
        let (offset, size): (u32, u32) = (fit(out.len())?, fit(data.len())?);
        // The fields the local and the central header share: version needed (2.0), flags (UTF-8
        // name), method (stored), time, date (1980-01-01), CRC, both sizes, name and extra length.
        let mut shared = Vec::with_capacity(26);
        [20u16, 0x0800, 0, 0, 0x21].iter().for_each(|v| shared.extend(v.to_le_bytes()));
        [crc32(data), size, size].iter().for_each(|v| shared.extend(v.to_le_bytes()));
        shared.extend(fit::<u16>(name.len())?.to_le_bytes());
        shared.extend([0; 2]);
        out.extend((LOCAL as u32).to_le_bytes());
        out.extend(&shared);
        out.extend(name);
        out.extend(data);
        central.extend((CENTRAL as u32).to_le_bytes());
        central.extend(20u16.to_le_bytes()); // version made by
        central.extend(&shared);
        central.extend([0; 10]); // comment length, disk number, internal and external attributes
        central.extend(offset.to_le_bytes());
        central.extend(name);
    }
    let (count, start, size): (u16, u32, u32) = (fit(entries.len())?, fit(out.len())?, fit(central.len())?);
    out.extend(central);
    out.extend((END as u32).to_le_bytes());
    out.extend([0; 4]); // this disk, the disk the directory starts on
    out.extend(count.to_le_bytes());
    out.extend(count.to_le_bytes());
    out.extend(size.to_le_bytes());
    out.extend(start.to_le_bytes());
    out.extend([0; 2]); // comment length
    Ok(out)
}

fn slice(bytes: &[u8], at: u64, len: u64) -> Option<&[u8]> {
    bytes.get(usize::try_from(at).ok()?..usize::try_from(at.checked_add(len)?).ok()?)
}

/// A little-endian field of `len` bytes.
fn field(bytes: &[u8], at: u64, len: u64) -> Result<u64, Error> {
    let raw = slice(bytes, at, len).ok_or_else(|| Error::Zip("the ZIP file is truncated or not a ZIP file".into()))?;
    Ok(raw.iter().rev().fold(0, |v, &b| (v << 8) | u64::from(b)))
}

/// Whether unpacking `name` below a folder stays inside that folder on every platform.
fn is_safe(name: &str) -> bool {
    !name.contains(['\\', ':']) && !name.chars().any(char::is_control) && name.split('/').all(|part| !part.is_empty() && part != "." && part != "..")
}

/// Reads the entries of a ZIP file as `(name, bytes)`, the bytes borrowed from `bytes`. Folder
/// entries are skipped. Compressed or encrypted entries, unsafe names, bad checksums and anything
/// pointing outside the file are errors.
pub fn read(bytes: &[u8]) -> Result<Vec<(String, &[u8])>, Error> {
    let bad = |what: &str| Error::Zip(format!("cannot read the ZIP file: {what}"));
    // The end record is the last thing in the file, followed only by a comment of up to 64 KiB.
    let end = (bytes.len() as u64)
        .checked_sub(22)
        .and_then(|last| (0..=last).rev().take(1 << 16).find(|&at| field(bytes, at, 4).is_ok_and(|sig| sig == END)))
        .ok_or_else(|| Error::Zip("not a ZIP file".into()))?;
    let (count, mut at) = (field(bytes, end + 10, 2)?, field(bytes, end + 16, 4)?);
    let (mut entries, mut total) = (Vec::new(), 0u64);
    for _ in 0..count {
        if field(bytes, at, 4)? != CENTRAL {
            return Err(bad("its directory is damaged"));
        }
        let (flags, method) = (field(bytes, at + 8, 2)?, field(bytes, at + 10, 2)?);
        let (crc, packed, size) = (field(bytes, at + 16, 4)?, field(bytes, at + 20, 4)?, field(bytes, at + 24, 4)?);
        let (name_len, extra, comment, local) = (field(bytes, at + 28, 2)?, field(bytes, at + 30, 2)?, field(bytes, at + 32, 2)?, field(bytes, at + 42, 4)?);
        let name = slice(bytes, at + 46, name_len).and_then(|n| std::str::from_utf8(n).ok()).ok_or_else(|| bad("an entry name is not UTF-8"))?;
        at += 46 + name_len + extra + comment;
        if name.ends_with('/') && size == 0 {
            continue;
        }
        if !is_safe(name) {
            return Err(bad(&format!("the entry name '{}' is not a safe relative path", name.escape_debug())));
        }
        if flags & 1 != 0 || method != 0 || packed != size {
            return Err(bad(&format!("'{name}' is compressed or encrypted; only stored entries are supported")));
        }
        // Entries can't hold more than the file does, so overlapping entries can't multiply it.
        total += size;
        if field(bytes, local, 4)? != LOCAL || total > bytes.len() as u64 {
            return Err(bad(&format!("'{name}' points outside the file")));
        }
        let start = local + 30 + field(bytes, local + 26, 2)? + field(bytes, local + 28, 2)?;
        let data = slice(bytes, start, size).ok_or_else(|| bad(&format!("'{name}' is larger than the file")))?;
        if u64::from(crc32(data)) != crc {
            return Err(bad(&format!("'{name}' fails its checksum")));
        }
        entries.push((name.to_string(), data));
    }
    Ok(entries)
}

/// Returns an iterator over entry names in a ZIP archive. Folder entries (ending with `/`) are skipped.
pub fn entry_names(bytes: &[u8]) -> Result<impl Iterator<Item = String>, Error> {
    let end = (bytes.len() as u64)
        .checked_sub(22)
        .and_then(|last| (0..=last).rev().take(1 << 16).find(|&at| field(bytes, at, 4).is_ok_and(|sig| sig == END)))
        .ok_or_else(|| Error::Zip("not a ZIP file".into()))?;
    let (count, mut at) = (field(bytes, end + 10, 2)?, field(bytes, end + 16, 4)?);

    Ok((0..count).filter_map(move |_| {
        let name_len = field(bytes, at + 28, 2).ok()?;
        let name = slice(bytes, at + 46, name_len).and_then(|n| std::str::from_utf8(n).ok())?;
        at += 46 + name_len + field(bytes, at + 30, 2).ok()? + field(bytes, at + 32, 2).ok()?;
        if name.ends_with('/') {
            None
        } else {
            Some(name.to_string())
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        write(&[("project.loopproj", &b"{}"[..]), ("samples/kick drum \u{e9}.wav", &[1, 2, 3, 250][..]), ("samples/empty.wav", &[][..])]).unwrap()
    }

    #[test]
    fn written_archives_read_back() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        let zip = sample();
        let entries = read(&zip).unwrap();
        assert_eq!(
            entries,
            [
                ("project.loopproj".to_string(), &b"{}"[..]),
                ("samples/kick drum \u{e9}.wav".to_string(), &[1, 2, 3, 250][..]),
                ("samples/empty.wav".to_string(), &[][..])
            ]
        );
        assert_eq!(&zip[..4], b"PK\x03\x04");
        assert_eq!(read(&write(&[] as &[(&str, &[u8])]).unwrap()).unwrap(), []);
        // A trailing archive comment and a folder entry are fine.
        let mut commented = write(&[("samples/", &[][..]), ("samples/a.wav", &b"abc"[..])]).unwrap();
        let end = commented.len();
        commented[end - 2] = 5;
        commented.extend(b"hello");
        assert_eq!(read(&commented).unwrap(), [("samples/a.wav".to_string(), &b"abc"[..])]);
    }

    #[test]
    fn names_that_escape_the_folder_are_rejected() {
        for name in [
            "../evil.wav",
            "samples/../../evil.wav",
            "/etc/passwd",
            "C:/Windows/evil.dll",
            "C:evil",
            "..\\evil.wav",
            "\\\\server\\share",
            "samples//a",
            "./a",
            "a/.",
            "",
            "a\0b",
            "..",
        ] {
            assert!(read(&write(&[(name, b"x")]).unwrap()).is_err(), "{name:?}");
        }
        for name in ["a", "samples/a.b/c..d", "...", "samples/ü.wav"] {
            assert!(read(&write(&[(name, b"x")]).unwrap()).is_ok(), "{name:?}");
        }
    }

    #[test]
    fn damaged_truncated_and_lying_archives_are_errors_not_panics() {
        let zip = sample();
        assert!(read(&[]).is_err() && read(b"PK\x05\x06").is_err() && read(&[0x50; 4096]).is_err());
        for cut in 0..zip.len() {
            assert!(read(&zip[..cut]).is_err(), "cut at {cut}");
            assert!(read(&zip[cut.max(1)..]).is_err(), "start at {cut}");
        }
        // Every single-byte corruption is either caught or leaves a readable archive; none panics.
        for at in 0..zip.len() {
            let mut bad = zip.clone();
            bad[at] ^= 0xFF;
            let _ = read(&bad);
        }
        let data = zip.windows(4).position(|w| w == [1, 2, 3, 250]).unwrap();
        let mut bad = zip.clone();
        bad[data] = 9;
        assert!(read(&bad).is_err(), "checksum");
        // The directory starts right after the last entry's data: patch sizes, offsets and the method there.
        let directory = u32::from_le_bytes(zip[zip.len() - 6..zip.len() - 2].try_into().unwrap()) as usize;
        for (field, value) in [(20, u32::MAX), (24, u32::MAX), (20, 1 << 20), (42, u32::MAX), (42, zip.len() as u32), (10, 8), (8, 1)] {
            let mut bad = zip.clone();
            bad[directory + field..directory + field + 4].copy_from_slice(&value.to_le_bytes());
            if field == 20 && value == 1 << 20 {
                bad[directory + 24..directory + 28].copy_from_slice(&value.to_le_bytes());
            }
            assert!(read(&bad).is_err(), "field {field} = {value}");
        }
        // An entry count beyond the directory.
        let mut bad = zip.clone();
        let end = bad.len();
        bad[end - 12..end - 10].copy_from_slice(&u16::MAX.to_le_bytes());
        assert!(read(&bad).is_err());
        // Many entries sharing one stretch of data would unpack to more than the file holds.
        let one = write(&[("a", vec![7u8; 1000])]).unwrap();
        let directory = u32::from_le_bytes(one[one.len() - 6..one.len() - 2].try_into().unwrap()) as usize;
        let record = &one[directory..one.len() - 22];
        let mut bomb = one[..directory].to_vec();
        (0..10).for_each(|_| bomb.extend(record));
        bomb.extend(&one[one.len() - 22..one.len() - 14]);
        bomb.extend([10, 0, 10, 0]);
        bomb.extend((record.len() as u32 * 10).to_le_bytes());
        bomb.extend(&one[one.len() - 6..]);
        assert!(read(&one).is_ok() && read(&bomb).is_err());
    }
}
