use crate::invalid;
use flate2::read::DeflateDecoder;
use std::io::Read;
use xcmcp_core::ToolError;

const EOCD: u32 = 0x06054b50;
const CENTRAL: u32 = 0x02014b50;
const MAX_ENTRIES: usize = 100_000;
const MAX_NAME: usize = 4096;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArchiveEntry {
    pub name: String,
    pub compressed_size: u32,
    pub uncompressed_size: u32,
    pub method: u16,
    pub crc32: u32,
    pub directory: bool,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArchiveIndex {
    pub entries: Vec<ArchiveEntry>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ZipCatalogEntry {
    pub name: String,
    pub compressed_size: u32,
    pub uncompressed_size: u32,
    pub method: u16,
    pub crc32: u32,
    pub directory: bool,
    pub problems: Vec<String>,
}

/// Reads only the ZIP central directory. No payload is extracted or executed.
/// Rejects encrypted, symlink, traversal, duplicate and oversized entries.
pub fn inspect_zip(bytes: &[u8], max_uncompressed: u64) -> Result<ArchiveIndex, ToolError> {
    let search_start = bytes.len().saturating_sub(65_557);
    let eocd_offset = (search_start..bytes.len().saturating_sub(3))
        .rev()
        .find(|&i| read_u32(bytes, i) == Some(EOCD))
        .ok_or_else(|| invalid("ZIP end record not found"))?;
    let disk =
        read_u16(bytes, eocd_offset + 4).ok_or_else(|| invalid("Truncated ZIP end record"))?;
    let central_disk =
        read_u16(bytes, eocd_offset + 6).ok_or_else(|| invalid("Truncated ZIP end record"))?;
    let disk_entries =
        read_u16(bytes, eocd_offset + 8).ok_or_else(|| invalid("Truncated ZIP end record"))?;
    let entry_count = read_u16(bytes, eocd_offset + 10)
        .ok_or_else(|| invalid("Truncated ZIP end record"))? as usize;
    let central_size = read_u32(bytes, eocd_offset + 12)
        .ok_or_else(|| invalid("Truncated ZIP end record"))? as usize;
    let central_offset = read_u32(bytes, eocd_offset + 16)
        .ok_or_else(|| invalid("Truncated ZIP end record"))? as usize;
    let comment_len = read_u16(bytes, eocd_offset + 20)
        .ok_or_else(|| invalid("Truncated ZIP end record"))? as usize;
    if disk != 0
        || central_disk != 0
        || entry_count != disk_entries as usize
        || entry_count == u16::MAX as usize
        || central_offset == u32::MAX as usize
        || central_size == u32::MAX as usize
    {
        return Err(invalid("Multi-disk and ZIP64 archives are not supported"));
    }
    if entry_count > MAX_ENTRIES
        || eocd_offset + 22 + comment_len != bytes.len()
        || central_offset
            .checked_add(central_size)
            .map_or(true, |end| end > eocd_offset)
    {
        return Err(invalid("Invalid ZIP directory bounds"));
    }
    let mut cursor = central_offset;
    let mut total = 0u64;
    let mut names = std::collections::HashSet::new();
    let mut entries = Vec::with_capacity(entry_count);
    for _ in 0..entry_count {
        if read_u32(bytes, cursor) != Some(CENTRAL) {
            return Err(invalid("Invalid ZIP directory entry"));
        }
        let made_by = read_u16(bytes, cursor + 4).ok_or_else(|| invalid("Truncated ZIP entry"))?;
        let flags = read_u16(bytes, cursor + 8).ok_or_else(|| invalid("Truncated ZIP entry"))?;
        let method = read_u16(bytes, cursor + 10).ok_or_else(|| invalid("Truncated ZIP entry"))?;
        let crc32 = read_u32(bytes, cursor + 16).ok_or_else(|| invalid("Truncated ZIP entry"))?;
        let compressed_size =
            read_u32(bytes, cursor + 20).ok_or_else(|| invalid("Truncated ZIP entry"))?;
        let uncompressed_size =
            read_u32(bytes, cursor + 24).ok_or_else(|| invalid("Truncated ZIP entry"))?;
        let name_len =
            read_u16(bytes, cursor + 28).ok_or_else(|| invalid("Truncated ZIP entry"))? as usize;
        let extra_len =
            read_u16(bytes, cursor + 30).ok_or_else(|| invalid("Truncated ZIP entry"))? as usize;
        let comment_len =
            read_u16(bytes, cursor + 32).ok_or_else(|| invalid("Truncated ZIP entry"))? as usize;
        let external =
            read_u32(bytes, cursor + 38).ok_or_else(|| invalid("Truncated ZIP entry"))?;
        let local_offset =
            read_u32(bytes, cursor + 42).ok_or_else(|| invalid("Truncated ZIP entry"))? as usize;
        if name_len == 0
            || name_len > MAX_NAME
            || flags & 1 != 0
            || compressed_size == u32::MAX
            || uncompressed_size == u32::MAX
        {
            return Err(invalid("Unsafe or unsupported ZIP entry"));
        }
        let end = cursor
            .checked_add(46 + name_len + extra_len + comment_len)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| invalid("Truncated ZIP entry"))?;
        let name = std::str::from_utf8(&bytes[cursor + 46..cursor + 46 + name_len])
            .map_err(|_| invalid("ZIP entry name is not UTF-8"))?
            .to_owned();
        if unsafe_name(&name) || !safe_archive_name(&name) || !names.insert(name.to_lowercase()) {
            return Err(invalid("ZIP contains unsafe or duplicate paths"));
        }
        let host = made_by >> 8;
        let unix_mode = external >> 16;
        if host == 3 && unix_mode & 0o170000 == 0o120000 {
            return Err(invalid("ZIP symbolic links are not allowed"));
        }
        if read_u32(bytes, local_offset) != Some(0x04034b50) {
            return Err(invalid("Invalid ZIP local file header"));
        }
        let local_name_len = read_u16(bytes, local_offset + 26)
            .ok_or_else(|| invalid("Truncated ZIP local header"))?
            as usize;
        let local_extra_len = read_u16(bytes, local_offset + 28)
            .ok_or_else(|| invalid("Truncated ZIP local header"))?
            as usize;
        let data_start = local_offset
            .checked_add(30 + local_name_len + local_extra_len)
            .ok_or_else(|| invalid("ZIP data offset overflow"))?;
        if data_start
            .checked_add(compressed_size as usize)
            .map_or(true, |end| end > central_offset)
        {
            return Err(invalid("ZIP entry data exceeds archive bounds"));
        }
        total = total
            .checked_add(uncompressed_size as u64)
            .ok_or_else(|| invalid("ZIP size overflow"))?;
        if total > max_uncompressed {
            return Err(invalid("ZIP expands beyond size limit"));
        }
        entries.push(ArchiveEntry {
            directory: name.ends_with('/'),
            name,
            compressed_size,
            uncompressed_size,
            method,
            crc32,
        });
        cursor = end;
    }
    if cursor != central_offset + central_size {
        return Err(invalid("ZIP directory size mismatch"));
    }
    Ok(ArchiveIndex { entries })
}

/// Return the same per-member safety diagnostics used by the native archive
/// tools. Unsafe archive members remain visible but are never extractable.
pub fn catalog_zip(bytes: &[u8]) -> Result<Vec<ZipCatalogEntry>, ToolError> {
    let (central_offset, central_size, count, eocd_offset) = zip_bounds(bytes)?;
    if count > 10_000 {
        return Err(invalid("Too many ZIP entries"));
    }
    let mut cursor = central_offset;
    let mut entries = Vec::with_capacity(count);
    let mut name_counts = std::collections::HashMap::<String, usize>::new();
    for _ in 0..count {
        if read_u32(bytes, cursor) != Some(CENTRAL) {
            return Err(invalid("Invalid ZIP entry"));
        }
        let made_by = read_u16(bytes, cursor + 4).ok_or_else(|| invalid("Truncated ZIP entry"))?;
        let flags = read_u16(bytes, cursor + 8).ok_or_else(|| invalid("Truncated ZIP entry"))?;
        let method = read_u16(bytes, cursor + 10).ok_or_else(|| invalid("Truncated ZIP entry"))?;
        let crc32 = read_u32(bytes, cursor + 16).ok_or_else(|| invalid("Truncated ZIP entry"))?;
        let compressed_size =
            read_u32(bytes, cursor + 20).ok_or_else(|| invalid("Truncated ZIP entry"))?;
        let uncompressed_size =
            read_u32(bytes, cursor + 24).ok_or_else(|| invalid("Truncated ZIP entry"))?;
        let name_len =
            read_u16(bytes, cursor + 28).ok_or_else(|| invalid("Truncated ZIP entry"))? as usize;
        let extra_len =
            read_u16(bytes, cursor + 30).ok_or_else(|| invalid("Truncated ZIP entry"))? as usize;
        let comment_len =
            read_u16(bytes, cursor + 32).ok_or_else(|| invalid("Truncated ZIP entry"))? as usize;
        let external =
            read_u32(bytes, cursor + 38).ok_or_else(|| invalid("Truncated ZIP entry"))?;
        let local_offset =
            read_u32(bytes, cursor + 42).ok_or_else(|| invalid("Truncated ZIP entry"))? as usize;
        let end = cursor
            .checked_add(46 + name_len + extra_len + comment_len)
            .filter(|end| *end <= eocd_offset)
            .ok_or_else(|| invalid("Truncated ZIP entry"))?;
        let raw_name = bytes
            .get(cursor + 46..cursor + 46 + name_len)
            .ok_or_else(|| invalid("Truncated ZIP entry"))?;
        let name = decode_zip_name(raw_name, flags)?.replace('\\', "/");
        let directory = name.ends_with('/');
        let key = name.trim_end_matches('/').to_lowercase();
        *name_counts.entry(key).or_default() += 1;

        let mut problems = Vec::new();
        if !safe_archive_name(&name) {
            problems.push("unsafe-path".to_owned());
        }
        if flags & 1 != 0 {
            problems.push("encrypted".to_owned());
        }
        let unix_mode = external >> 16;
        if made_by >> 8 == 3 && unix_mode & 0o170000 == 0o120000 {
            problems.push("symlink".to_owned());
        }
        if uncompressed_size > 8 * 1024 * 1024 {
            problems.push("member-too-large".to_owned());
        }
        if !matches!(method, 0 | 8) {
            problems.push("unsupported-compression".to_owned());
        }
        if compressed_size == u32::MAX
            || uncompressed_size == u32::MAX
            || local_offset == u32::MAX as usize
        {
            return Err(invalid("ZIP64 archives are not supported"));
        }
        // An invalid offset stays an explicit unreadable member in the list,
        // matching the C++ catalogue's lazy local-header verification.
        if local_offset >= central_offset {
            problems.push("invalid-local-header".to_owned());
        }
        entries.push(ZipCatalogEntry {
            name,
            compressed_size,
            uncompressed_size,
            method,
            crc32,
            directory,
            problems,
        });
        cursor = end;
    }
    if cursor != central_offset + central_size {
        return Err(invalid("ZIP central directory size mismatch"));
    }
    for entry in &mut entries {
        let key = entry.name.trim_end_matches('/').to_lowercase();
        if name_counts.get(&key).copied().unwrap_or(0) != 1 {
            entry.problems.push("ambiguous-name".to_owned());
        }
    }
    Ok(entries)
}

/// Extract one safe member and verify its local record, uncompressed length,
/// and CRC before returning any bytes.
pub fn read_zip_member(bytes: &[u8], requested: &str, maximum: u64) -> Result<Vec<u8>, ToolError> {
    let entries = catalog_zip(bytes)?;
    let mut matching = entries.iter().filter(|entry| entry.name == requested);
    let entry = matching
        .next()
        .ok_or_else(|| invalid("ZIP member not found"))?;
    if matching.next().is_some() {
        return Err(invalid("Ambiguous ZIP member"));
    }
    if entry.directory || !entry.problems.is_empty() {
        return Err(invalid(format!(
            "ZIP member is not readable: {}",
            serde_json::to_string(&entry.problems).unwrap_or_default()
        )));
    }
    if entry.uncompressed_size as u64 > maximum {
        return Err(invalid("ZIP member exceeds size limit"));
    }

    let (central_offset, _, _, _) = zip_bounds(bytes)?;
    let mut cursor = central_offset;
    let mut local_offset = None;
    let mut flags = 0;
    while cursor + 46 <= bytes.len() && read_u32(bytes, cursor) == Some(CENTRAL) {
        let name_len =
            read_u16(bytes, cursor + 28).ok_or_else(|| invalid("Truncated ZIP entry"))? as usize;
        let extra_len =
            read_u16(bytes, cursor + 30).ok_or_else(|| invalid("Truncated ZIP entry"))? as usize;
        let comment_len =
            read_u16(bytes, cursor + 32).ok_or_else(|| invalid("Truncated ZIP entry"))? as usize;
        let raw = bytes
            .get(cursor + 46..cursor + 46 + name_len)
            .ok_or_else(|| invalid("Truncated ZIP entry"))?;
        let entry_flags =
            read_u16(bytes, cursor + 8).ok_or_else(|| invalid("Truncated ZIP entry"))?;
        let name = decode_zip_name(raw, entry_flags)?.replace('\\', "/");
        if name == requested {
            local_offset = Some(
                read_u32(bytes, cursor + 42).ok_or_else(|| invalid("Truncated ZIP entry"))?
                    as usize,
            );
            flags = entry_flags;
            break;
        }
        cursor = cursor
            .checked_add(46 + name_len + extra_len + comment_len)
            .ok_or_else(|| invalid("ZIP entry bounds overflow"))?;
    }
    let local_offset = local_offset.ok_or_else(|| invalid("ZIP member not found"))?;
    if read_u32(bytes, local_offset) != Some(0x04034b50) {
        return Err(invalid("Invalid ZIP local header"));
    }
    if read_u16(bytes, local_offset + 6) != Some(flags)
        || read_u16(bytes, local_offset + 8) != Some(entry.method)
    {
        return Err(invalid("ZIP header mismatch"));
    }
    let local_name_len = read_u16(bytes, local_offset + 26)
        .ok_or_else(|| invalid("Truncated ZIP local header"))? as usize;
    let local_extra_len = read_u16(bytes, local_offset + 28)
        .ok_or_else(|| invalid("Truncated ZIP local header"))? as usize;
    let local_name = bytes
        .get(local_offset + 30..local_offset + 30 + local_name_len)
        .ok_or_else(|| invalid("Truncated ZIP local header"))?;
    let local_name = decode_zip_name(local_name, flags)?.replace('\\', "/");
    if local_name != requested {
        return Err(invalid("ZIP local and central names differ"));
    }
    let data_start = local_offset
        .checked_add(30 + local_name_len + local_extra_len)
        .ok_or_else(|| invalid("ZIP data offset overflow"))?;
    let data_end = data_start
        .checked_add(entry.compressed_size as usize)
        .filter(|end| *end <= central_offset)
        .ok_or_else(|| invalid("Truncated ZIP member"))?;
    let packed = bytes
        .get(data_start..data_end)
        .ok_or_else(|| invalid("Truncated ZIP member"))?;
    let unpacked = if entry.method == 0 {
        packed.to_vec()
    } else {
        let decoder = DeflateDecoder::new(packed);
        let mut output = Vec::with_capacity(entry.uncompressed_size as usize);
        decoder
            .take(maximum.saturating_add(1))
            .read_to_end(&mut output)
            .map_err(|_| invalid("Invalid DEFLATE stream"))?;
        output
    };
    if unpacked.len() != entry.uncompressed_size as usize || crc32(&unpacked) != entry.crc32 {
        return Err(invalid("ZIP member CRC or size mismatch"));
    }
    Ok(unpacked)
}

fn decode_zip_name(raw_name: &[u8], flags: u16) -> Result<String, ToolError> {
    if flags & (1 << 11) != 0 {
        return std::str::from_utf8(raw_name)
            .map(str::to_owned)
            .map_err(|_| invalid("ZIP entry name is not UTF-8"));
    }

    const CP437_HIGH: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■ ";
    let mut decoded = String::with_capacity(raw_name.len());
    for &byte in raw_name {
        if byte < 0x80 {
            decoded.push(char::from(byte));
        } else {
            let glyph = CP437_HIGH
                .chars()
                .nth((byte - 0x80) as usize)
                .expect("the CP437 extension has 128 characters");
            decoded.push(glyph);
        }
    }
    Ok(decoded)
}

fn zip_bounds(bytes: &[u8]) -> Result<(usize, usize, usize, usize), ToolError> {
    let search_start = bytes.len().saturating_sub(65_557);
    let eocd_offset = (search_start..bytes.len().saturating_sub(3))
        .rev()
        .find(|&offset| read_u32(bytes, offset) == Some(EOCD))
        .ok_or_else(|| invalid("ZIP end record not found"))?;
    let disk =
        read_u16(bytes, eocd_offset + 4).ok_or_else(|| invalid("Truncated ZIP end record"))?;
    let central_disk =
        read_u16(bytes, eocd_offset + 6).ok_or_else(|| invalid("Truncated ZIP end record"))?;
    let disk_count =
        read_u16(bytes, eocd_offset + 8).ok_or_else(|| invalid("Truncated ZIP end record"))?;
    let count = read_u16(bytes, eocd_offset + 10)
        .ok_or_else(|| invalid("Truncated ZIP end record"))? as usize;
    let central_size = read_u32(bytes, eocd_offset + 12)
        .ok_or_else(|| invalid("Truncated ZIP end record"))? as usize;
    let central_offset = read_u32(bytes, eocd_offset + 16)
        .ok_or_else(|| invalid("Truncated ZIP end record"))? as usize;
    let comment_len = read_u16(bytes, eocd_offset + 20)
        .ok_or_else(|| invalid("Truncated ZIP end record"))? as usize;
    if disk != 0
        || central_disk != 0
        || disk_count as usize != count
        || count == u16::MAX as usize
        || central_size == u32::MAX as usize
        || central_offset == u32::MAX as usize
    {
        return Err(invalid("Multi-disk and ZIP64 archives are not supported"));
    }
    if eocd_offset + 22 + comment_len != bytes.len()
        || central_offset
            .checked_add(central_size)
            .filter(|end| *end <= eocd_offset)
            .is_none()
    {
        return Err(invalid("Invalid ZIP central directory bounds"));
    }
    Ok((central_offset, central_size, count, eocd_offset))
}

fn safe_archive_name(name: &str) -> bool {
    let trimmed = name.trim_end_matches('/');
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.contains(':')
        || name.contains('\0')
    {
        return false;
    }
    trimmed.split('/').all(|part| {
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.starts_with(' ')
            || part.ends_with([' ', '.'])
        {
            return false;
        }
        if part.chars().any(|ch| ch < ' ' || "<>:\"|?*".contains(ch)) {
            return false;
        }
        let base = part.split('.').next().unwrap_or("").to_ascii_lowercase();
        !matches!(base.as_str(), "con" | "prn" | "aux" | "nul")
            && !(base.len() == 4
                && (base.starts_with("com") || base.starts_with("lpt"))
                && matches!(base.as_bytes()[3], b'1'..=b'9'))
    })
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in bytes {
        crc ^= *byte as u32;
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (0u32.wrapping_sub(crc & 1)));
        }
    }
    !crc
}

fn unsafe_name(name: &str) -> bool {
    if name.starts_with('/')
        || name.starts_with('\\')
        || name.contains(':')
        || name.contains('\\')
        || name.contains('\0')
    {
        return true;
    }
    name.split('/').any(|part| part == ".." || part == ".")
}
fn read_u16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}
fn read_u32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    // A tiny stored ZIP fixture assembled from its documented local/central records.
    fn zip(name: &str) -> Vec<u8> {
        zip_bytes(name.as_bytes(), 0)
    }

    fn zip_bytes(n: &[u8], flags: u16) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&0x04034b50u32.to_le_bytes());
        b.extend_from_slice(&20u16.to_le_bytes());
        b.extend_from_slice(&flags.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(&[0; 4]);
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&(n.len() as u16).to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(n);
        let central = b.len();
        b.extend_from_slice(&CENTRAL.to_le_bytes());
        b.extend_from_slice(&20u16.to_le_bytes());
        b.extend_from_slice(&20u16.to_le_bytes());
        b.extend_from_slice(&flags.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(&[0; 4]);
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&(n.len() as u16).to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(n);
        let size = b.len() - central;
        b.extend_from_slice(&EOCD.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&(size as u32).to_le_bytes());
        b.extend_from_slice(&(central as u32).to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b
    }
    #[test]
    fn indexes_safe_archive_and_rejects_traversal() {
        assert_eq!(
            inspect_zip(&zip("safe/file.txt"), 10).unwrap().entries[0].name,
            "safe/file.txt"
        );
        assert!(inspect_zip(&zip("../escape"), 10).is_err());
        let mut oversized = zip("safe/file.txt");
        let central = 30 + "safe/file.txt".len();
        oversized[central + 24..central + 28].copy_from_slice(&1u32.to_le_bytes());
        assert!(inspect_zip(&oversized, 0).is_err());
    }

    #[test]
    fn zip_names_match_cpp_codepage_and_separator_rules() {
        let legacy = zip_bytes(b"caf\x82.txt", 0);
        assert_eq!(catalog_zip(&legacy).unwrap()[0].name, "café.txt");
        assert!(read_zip_member(&legacy, "café.txt", 10).unwrap().is_empty());

        let normalized = zip_bytes(b"dir\\file.txt", 1 << 11);
        assert_eq!(catalog_zip(&normalized).unwrap()[0].name, "dir/file.txt");
        assert!(read_zip_member(&normalized, "dir/file.txt", 10)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn leading_space_segments_are_unsafe_and_not_extractable() {
        let archive = zip("dir/ file.txt");
        let entries = catalog_zip(&archive).unwrap();
        assert!(entries[0]
            .problems
            .iter()
            .any(|problem| problem == "unsafe-path"));
        assert!(read_zip_member(&archive, "dir/ file.txt", 10).is_err());
        assert!(inspect_zip(&archive, 10).is_err());
    }
}
