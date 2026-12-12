use crate::invalid;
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
        if unsafe_name(&name) || !names.insert(name.to_lowercase()) {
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
        let n = name.as_bytes();
        let mut b = Vec::new();
        b.extend_from_slice(&0x04034b50u32.to_le_bytes());
        b.extend_from_slice(&20u16.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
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
        b.extend_from_slice(&0u16.to_le_bytes());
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
}
