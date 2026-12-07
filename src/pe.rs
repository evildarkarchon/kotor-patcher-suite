//! Minimal PE32 image helper: VA <-> file offset translation, PE checksum recomputation,
//! and atomic file replacement.

use std::fs;
use std::io::Write;
use std::path::Path;

/// One PE section header reduced to address translation needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    pub name: String,
    pub virtual_address: u32,
    pub virtual_size: u32,
    pub raw_offset: u32,
    pub raw_size: u32,
}

/// Mutable view over a 32-bit x86 PE image (`swkotor.exe`).
#[derive(Clone, Debug)]
pub struct PeImage {
    pub data: Vec<u8>,
    pub image_base: u32,
    pub checksum_offset: usize,
    pub sections: Vec<Section>,
}

impl PeImage {
    /// Parses a PE32 (i386) image from raw bytes.
    ///
    /// # Errors
    /// Returns a readable error if the buffer is not a valid 32-bit x86 PE image.
    pub fn parse(data: Vec<u8>) -> Result<Self, String> {
        if data.len() < 0x40 || &data[0..2] != b"MZ" {
            return Err("Not a PE executable (missing MZ header).".into());
        }
        let pe_offset = u32_le(&data, 0x3C)? as usize;
        if data.get(pe_offset..pe_offset + 4) != Some(b"PE\0\0") {
            return Err("Not a PE executable (missing PE signature).".into());
        }
        let machine = u16_le(&data, pe_offset + 4)?;
        if machine != 0x014C {
            return Err(format!("Unexpected PE machine type 0x{machine:04x}; expected x86 (0x014c)."));
        }
        let num_sections = u16_le(&data, pe_offset + 6)? as usize;
        let opt_size = u16_le(&data, pe_offset + 20)? as usize;
        let opt = pe_offset + 24;
        if opt + opt_size > data.len() || opt_size < 68 {
            return Err("PE optional header is truncated.".into());
        }
        let image_base = u32_le(&data, opt + 28)?;
        let checksum_offset = opt + 64;

        let mut sections = Vec::with_capacity(num_sections);
        let sec_table = opt + opt_size;
        for i in 0..num_sections {
            let base = sec_table + i * 40;
            if base + 40 > data.len() {
                return Err("PE section table is truncated.".into());
            }
            let raw_name = &data[base..base + 8];
            let name: String = raw_name.iter().take_while(|b| **b != 0).map(|b| *b as char).collect();
            let virtual_size = u32_le(&data, base + 8)?;
            let rva = u32_le(&data, base + 12)?;
            let raw_size = u32_le(&data, base + 16)?;
            let raw_offset = u32_le(&data, base + 20)?;
            sections.push(Section {
                name,
                virtual_address: image_base.wrapping_add(rva),
                virtual_size,
                raw_offset,
                raw_size,
            });
        }
        Ok(Self { data, image_base, checksum_offset, sections })
    }

    /// Translates a virtual address range `[va, va + len)` into a file offset.
    /// Also maps PE header bytes inside `[image_base, image_base + first_section_raw_offset)`.
    pub fn va_to_file_offset(&self, va: u32, len: usize) -> Option<usize> {
        let end_va = va.checked_add(u32::try_from(len).ok()?)?;
        // Header range (e.g. COFF Characteristics at 0x400926)
        let first_raw = self.sections.iter().map(|s| s.raw_offset).filter(|&o| o > 0).min().unwrap_or(0x1000);
        if va >= self.image_base && end_va <= self.image_base.saturating_add(first_raw) {
            let off = (va - self.image_base) as usize;
            if off + len <= self.data.len() {
                return Some(off);
            }
        }
        for s in &self.sections {
            let backed = s.virtual_size.min(s.raw_size);
            if va >= s.virtual_address && end_va <= s.virtual_address.saturating_add(backed) {
                let off = s.raw_offset as usize + (va - s.virtual_address) as usize;
                if off + len <= self.data.len() {
                    return Some(off);
                }
            }
        }
        None
    }

    /// Computes the standard Windows ImageHlp `CheckSumMappedFile` PE checksum.
    pub fn compute_checksum(&self) -> u32 {
        let mut total: u64 = 0;
        let len = self.data.len();
        let mut i = 0usize;
        while i < len {
            if i >= self.checksum_offset && i < self.checksum_offset + 4 {
                i += 2;
                continue;
            }
            let lo = self.data[i] as u64;
            let hi = if i + 1 < len { self.data[i + 1] as u64 } else { 0 };
            let word = lo | (hi << 8);
            total += word;
            total = (total & 0xFFFF) + (total >> 16);
            i += 2;
        }
        total = (total & 0xFFFF) + (total >> 16);
        ((total + len as u64) & 0xFFFF_FFFF) as u32
    }

    /// Returns the checksum currently stored in the PE optional header.
    pub fn stored_checksum(&self) -> u32 {
        u32_le(&self.data, self.checksum_offset).unwrap_or(0)
    }

    /// Recomputes and stores the PE optional-header checksum in place.
    pub fn update_checksum(&mut self) {
        let sum = self.compute_checksum();
        self.data[self.checksum_offset..self.checksum_offset + 4].copy_from_slice(&sum.to_le_bytes());
    }
}

/// Writes `bytes` atomically to `path` via a temporary file in the same directory, then renames
/// it over `path`. Prevents half-written executables if the process is interrupted or the target
/// is locked.
///
/// # Errors
/// Returns a readable message if creating, writing, or replacing the file fails.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("swkotor.exe");
    let pid = std::process::id();
    let mut tmp = parent.join(format!(".{file_name}.{pid}.tmp"));
    let mut attempt = 0u32;
    while tmp.exists() {
        attempt += 1;
        tmp = parent.join(format!(".{file_name}.{pid}.{attempt}.tmp"));
    }

    let write_res = (|| -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("Couldn't write temporary file for {}: {e}", path.display()));
    }

    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "Couldn't update {} (is the game still running, or is the folder read-only?): {e}",
            path.display()
        ));
    }
    Ok(())
}

fn u16_le(d: &[u8], at: usize) -> Result<u16, String> {
    let b = d.get(at..at + 2).ok_or("PE header is truncated.")?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn u32_le(d: &[u8], at: usize) -> Result<u32, String> {
    let b = d.get(at..at + 4).ok_or("PE header is truncated.")?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Builds a minimal valid PE32 image for checksum and VA translation tests.
    pub fn minimal_pe(size: usize) -> Vec<u8> {
        let mut d = vec![0u8; size.max(0x2000)];
        d[0..2].copy_from_slice(b"MZ");
        let pe = 0x80usize;
        d[0x3C..0x40].copy_from_slice(&(pe as u32).to_le_bytes());
        d[pe..pe + 4].copy_from_slice(b"PE\0\0");
        // Machine = i386, NumberOfSections = 1
        d[pe + 4..pe + 6].copy_from_slice(&0x014Cu16.to_le_bytes());
        d[pe + 6..pe + 8].copy_from_slice(&1u16.to_le_bytes());
        // SizeOfOptionalHeader = 0xE0
        d[pe + 20..pe + 22].copy_from_slice(&0x00E0u16.to_le_bytes());
        let opt = pe + 24;
        // ImageBase = 0x00400000
        d[opt + 28..opt + 32].copy_from_slice(&0x0040_0000u32.to_le_bytes());
        // One .text section mapped 1:1 from raw 0x1000 -> RVA 0x1000
        let sec = opt + 0xE0;
        d[sec..sec + 5].copy_from_slice(b".text");
        let text_len = (d.len() - 0x1000) as u32;
        d[sec + 8..sec + 12].copy_from_slice(&text_len.to_le_bytes()); // VirtualSize
        d[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes()); // RVA
        d[sec + 16..sec + 20].copy_from_slice(&text_len.to_le_bytes()); // RawSize
        d[sec + 20..sec + 24].copy_from_slice(&0x1000u32.to_le_bytes()); // RawOffset
        d
    }

    #[test]
    fn parses_pe_and_computes_checksum() {
        let mut img = PeImage::parse(minimal_pe(0x2000)).unwrap();
        assert_eq!(img.image_base, 0x0040_0000);
        assert_eq!(img.va_to_file_offset(0x0040_1234, 4), Some(0x1234));
        assert_eq!(img.va_to_file_offset(0x0040_0926, 2), Some(0x0926));
        img.update_checksum();
        assert_eq!(img.stored_checksum(), img.compute_checksum());
        // Checksum stays stable if recomputed
        let sum = img.stored_checksum();
        img.update_checksum();
        assert_eq!(img.stored_checksum(), sum);
    }

    #[test]
    fn atomic_write_replaces_existing_file() {
        let dir = std::env::temp_dir().join(format!("kotor-suite-pe-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("test.bin");
        fs::write(&target, b"old").unwrap();
        write_atomic(&target, b"new-content").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new-content");
        // No leftover temp files
        let count = fs::read_dir(&dir).unwrap().count();
        assert_eq!(count, 1);
        fs::remove_dir_all(&dir).ok();
    }
}
