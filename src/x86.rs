//! Minimal x86-32 machine-code assembler for code-cave detours.
//!
//! Tracking the virtual address of each emitted instruction computes relative branch displacements
//! automatically instead of hand-counting byte offsets.

/// Encodes a signed 32-bit displacement for a near relative branch (`JMP`/`CALL`).
///
/// `src_va` is the instruction's start address and `insn_len` its total byte length.
pub fn rel32(src_va: u32, insn_len: u32, target_va: u32) -> [u8; 4] {
    let next_va = src_va.wrapping_add(insn_len);
    let disp = target_va.wrapping_sub(next_va) as i32;
    disp.to_le_bytes()
}

/// Encodes a 5-byte `JMP rel32` placed at `src_va` jumping to `target_va`.
pub fn jmp(src_va: u32, target_va: u32) -> [u8; 5] {
    let r = rel32(src_va, 5, target_va);
    [0xE9, r[0], r[1], r[2], r[3]]
}

/// Encodes a 5-byte `CALL rel32` placed at `src_va` calling `target_va`.
pub fn call(src_va: u32, target_va: u32) -> [u8; 5] {
    let r = rel32(src_va, 5, target_va);
    [0xE8, r[0], r[1], r[2], r[3]]
}

/// Encodes `MOV dword ptr [ESI + disp32], imm32` (`C7 /0`, ModRM `0x86`).
pub fn mov_esi_disp32_imm32(disp: u32, imm: i32) -> [u8; 10] {
    let mut out = [0u8; 10];
    out[0] = 0xC7;
    out[1] = 0x86;
    out[2..6].copy_from_slice(&disp.to_le_bytes());
    out[6..10].copy_from_slice(&imm.to_le_bytes());
    out
}

/// Append-only x86 byte buffer that tracks the current virtual address.
pub struct Assembler {
    base_va: u32,
    buf: Vec<u8>,
}

impl Assembler {
    pub fn new(base_va: u32) -> Self {
        Self { base_va, buf: Vec::new() }
    }

    /// Virtual address the next emitted byte will occupy.
    pub fn va(&self) -> u32 {
        self.base_va + self.buf.len() as u32
    }

    pub fn raw(&mut self, bytes: &[u8]) -> &mut Self {
        self.buf.extend_from_slice(bytes);
        self
    }

    pub fn jmp(&mut self, target_va: u32) -> &mut Self {
        let code = jmp(self.va(), target_va);
        self.raw(&code)
    }

    pub fn call(&mut self, target_va: u32) -> &mut Self {
        let code = call(self.va(), target_va);
        self.raw(&code)
    }

    pub fn finish(self) -> Vec<u8> {
        self.buf
    }
}

/// Builds a detour site: `JMP cave_va` padded with `0x90` (NOP) up to `original_len`.
pub fn detour_site(site_va: u32, cave_va: u32, original_len: usize) -> Vec<u8> {
    assert!(original_len >= 5, "detour site must be at least 5 bytes");
    let mut out = Vec::with_capacity(original_len);
    out.extend_from_slice(&jmp(site_va, cave_va));
    out.resize(original_len, 0x90);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jmp_displacements_match_expected() {
        assert_eq!(jmp(0x1000, 0x1010), [0xE9, 0x0B, 0x00, 0x00, 0x00]);
        assert_eq!(jmp(0x1010, 0x1000), [0xE9, 0xEB, 0xFF, 0xFF, 0xFF]);
    }
}
