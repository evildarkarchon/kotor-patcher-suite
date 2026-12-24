//! Minimal PE32 image helper: VA <-> file offset translation, PE checksum recomputation,
//! and atomic file replacement.

use std::fs;
use std::io::Write;
use std::path::Path;

/// One PE section header reduced to address translation needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Section {
    pub virtual_address: u32,
    pub virtual_size: u32,
    pub raw_offset: u32,
    pub raw_size: u32,
}

/// Mutable view over a 32-bit x86 PE image (`swkotor.exe`).
#[derive(Clone, Debug)]
pub(super) struct PeImage {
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
        let sig_end = pe_offset.checked_add(4).ok_or("PE header is truncated.")?;
        if data.get(pe_offset..sig_end) != Some(b"PE\0\0") {
            return Err("Not a PE executable (missing PE signature).".into());
        }
        let machine = u16_le(&data, pe_offset.checked_add(4).ok_or("PE header is truncated.")?)?;
        if machine != 0x014C {
            return Err(format!("Unexpected PE machine type 0x{machine:04x}; expected x86 (0x014c)."));
        }
        let num_sections = u16_le(&data, pe_offset.checked_add(6).ok_or("PE header is truncated.")?)? as usize;
        let opt_size = u16_le(&data, pe_offset.checked_add(20).ok_or("PE header is truncated.")?)? as usize;
        let opt = pe_offset.checked_add(24).ok_or("PE optional header is truncated.")?;
        let sec_table = opt.checked_add(opt_size).ok_or("PE optional header is truncated.")?;
        if sec_table > data.len() || opt_size < 68 {
            return Err("PE optional header is truncated.".into());
        }
        let opt_magic = u16_le(&data, opt)?;
        if opt_magic != 0x010B {
            return Err(format!(
                "Unexpected PE optional header magic 0x{opt_magic:04x}; expected PE32 (0x010b)."
            ));
        }
        let image_base = u32_le(&data, opt + 28)?;
        let checksum_offset = opt + 64;

        let mut sections = Vec::with_capacity(num_sections);
        for i in 0..num_sections {
            let base = i
                .checked_mul(40)
                .and_then(|off| sec_table.checked_add(off))
                .ok_or("PE section table is truncated.")?;
            let end = base.checked_add(40).ok_or("PE section table is truncated.")?;
            if end > data.len() {
                return Err("PE section table is truncated.".into());
            }
            let virtual_size = u32_le(&data, base + 8)?;
            let rva = u32_le(&data, base + 12)?;
            let raw_size = u32_le(&data, base + 16)?;
            let raw_offset = u32_le(&data, base + 20)?;
            let virtual_address = image_base
                .checked_add(rva)
                .ok_or("PE section virtual address overflows.")?;
            sections.push(Section {
                virtual_address,
                virtual_size,
                raw_offset,
                raw_size,
            });
        }
        Ok(Self { data, image_base, checksum_offset, sections })
    }

    /// Translates a virtual address range `[va, va + len)` into a file offset.
    /// Maps PE header bytes inside `[image_base, image_base + min(first_raw_offset, first_rva))`
    /// and section-backed bytes exclusively through the PE section table.
    pub fn va_to_file_offset(&self, va: u32, len: usize) -> Option<usize> {
        let end_va = va.checked_add(u32::try_from(len).ok()?)?;
        // Header range (e.g. COFF Characteristics at 0x400926), capped by both the earliest
        // raw section offset and the earliest section RVA so low section VAs never alias headers.
        let first_raw = self
            .sections
            .iter()
            .map(|s| s.raw_offset)
            .filter(|&o| o > 0)
            .min()
            .unwrap_or(0x1000);
        let first_rva = self
            .sections
            .iter()
            .filter_map(|s| s.virtual_address.checked_sub(self.image_base))
            .filter(|&r| r > 0)
            .min()
            .unwrap_or(0x1000);
        let header_limit = first_raw.min(first_rva);
        if va >= self.image_base && end_va <= self.image_base.saturating_add(header_limit) {
            let off = (va - self.image_base) as usize;
            if off.checked_add(len)? <= self.data.len() {
                return Some(off);
            }
        }
        for s in &self.sections {
            let backed = s.virtual_size.min(s.raw_size);
            if va >= s.virtual_address && end_va <= s.virtual_address.saturating_add(backed) {
                let off = (s.raw_offset as usize).checked_add((va - s.virtual_address) as usize)?;
                if off.checked_add(len)? <= self.data.len() {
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
pub(super) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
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
    let end = at.checked_add(2).ok_or("PE header is truncated.")?;
    let b = d.get(at..end).ok_or("PE header is truncated.")?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn u32_le(d: &[u8], at: usize) -> Result<u32, String> {
    let end = at.checked_add(4).ok_or("PE header is truncated.")?;
    let b = d.get(at..end).ok_or("PE header is truncated.")?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}
