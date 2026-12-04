//! Reading the names of the DLLs a Windows executable imports, from its bytes.
//!
//! The resident must never load DXGI or Direct3D: in S1, the first window of a process with
//! `dxgi.dll` loaded committed a 51 MiB private region on this PC. A DLL the executable imports
//! is loaded before `main`, so the check that keeps the resident lean reads the built
//! `mdcap.exe`'s import table and its delay-import table and fails on any graphics library
//! ([`FORBIDDEN`]). The PE format is read by hand here (headers, sections, the two directories),
//! which is a bounded job and needs no dependency.
//!
//! Deliberately not here: reading the file, following imports of the imported DLLs (a system DLL
//! the resident imports may load others; the test checks only what the build can control), and
//! anything about exports, resources or signatures.

/// DLLs the resident must not import: the DXGI and Direct3D family, composition, Direct2D,
/// DirectWrite, GDI+, OpenGL, Vulkan and the Windows imaging component.
pub const FORBIDDEN: &[&str] = &[
    "dxgi.dll",
    "d3d9.dll",
    "d3d10.dll",
    "d3d10_1.dll",
    "d3d11.dll",
    "d3d12.dll",
    "dcomp.dll",
    "dxcore.dll",
    "d2d1.dll",
    "dwrite.dll",
    "gdiplus.dll",
    "opengl32.dll",
    "vulkan-1.dll",
    "windowscodecs.dll",
    "d3dcompiler_47.dll",
];

/// The DLL names of an executable's imports, as written in the file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Imports {
    /// From the ordinary import table, loaded before the program starts.
    pub normal: Vec<String>,
    /// From the delay-import table, loaded on the first call into them.
    pub delayed: Vec<String>,
}

impl Imports {
    /// Every name in either table that is in [`FORBIDDEN`], compared without regard to case.
    pub fn forbidden(&self) -> Vec<String> {
        self.normal
            .iter()
            .chain(self.delayed.iter())
            .filter(|name| FORBIDDEN.iter().any(|f| f.eq_ignore_ascii_case(name)))
            .cloned()
            .collect()
    }
}

/// Read the import and delay-import DLL names of a PE file (32 or 64 bits).
///
/// Errors are plain reasons: not a PE file, a header or directory that points outside the
/// bytes, a table that does not end. A file with no import directory gives empty lists.
pub fn imports(bytes: &[u8]) -> Result<Imports, String> {
    let pe = Pe::open(bytes)?;
    let mut out = Imports::default();
    if let Some((rva, _)) = pe.directory(1) {
        let mut at = pe.offset(rva)?;
        for _ in 0..4096 {
            let descriptor = slice(bytes, at, 20)?;
            if descriptor.iter().all(|&b| b == 0) {
                return finish_delayed(&pe, out);
            }
            let name = u32_at(descriptor, 12)?;
            out.normal.push(pe.c_string(name)?);
            at += 20;
        }
        return Err(String::from("the import table does not end"));
    }
    finish_delayed(&pe, out)
}

/// Add the delay-import names to `out`.
fn finish_delayed(pe: &Pe<'_>, mut out: Imports) -> Result<Imports, String> {
    if let Some((rva, _)) = pe.directory(13) {
        let mut at = pe.offset(rva)?;
        for _ in 0..4096 {
            let descriptor = slice(pe.bytes, at, 32)?;
            let name = u32_at(descriptor, 4)?;
            if name == 0 {
                return Ok(out);
            }
            let attributes = u32_at(descriptor, 0)?;
            // Bit 0 set: the fields are RVAs. Clear (the old Visual C++ 6 form): addresses that
            // include the image base.
            let rva = if attributes & 1 == 1 {
                name
            } else {
                u32::try_from(u64::from(name).wrapping_sub(pe.image_base)).map_err(|_| {
                    String::from("a delay-import name address is below the image base")
                })?
            };
            out.delayed.push(pe.c_string(rva)?);
            at += 32;
        }
        return Err(String::from("the delay-import table does not end"));
    }
    Ok(out)
}

/// The parts of the headers the import tables need.
struct Pe<'a> {
    bytes: &'a [u8],
    image_base: u64,
    directories: Vec<(u32, u32)>,
    sections: Vec<(u32, u32, u32, u32)>,
}

impl<'a> Pe<'a> {
    fn open(bytes: &'a [u8]) -> Result<Pe<'a>, String> {
        if slice(bytes, 0, 2)? != b"MZ" {
            return Err(String::from("not an executable: no MZ header"));
        }
        let nt = u32_at(bytes, 0x3C)? as usize;
        if slice(bytes, nt, 4)? != b"PE\0\0" {
            return Err(String::from("not a PE file: no PE signature"));
        }
        let coff = nt + 4;
        let sections = u16_at(bytes, coff + 2)? as usize;
        let optional_size = u16_at(bytes, coff + 16)? as usize;
        let optional = coff + 20;
        let (image_base, count_at, dirs_at) = match u16_at(bytes, optional)? {
            0x10B => (
                u64::from(u32_at(bytes, optional + 28)?),
                optional + 92,
                optional + 96,
            ),
            0x20B => (
                u64_at(bytes, optional + 24)?,
                optional + 108,
                optional + 112,
            ),
            other => return Err(format!("unknown optional header magic {other:#x}")),
        };
        let count = (u32_at(bytes, count_at)? as usize).min(16);
        let mut directories = Vec::with_capacity(count);
        for i in 0..count {
            directories.push((
                u32_at(bytes, dirs_at + i * 8)?,
                u32_at(bytes, dirs_at + i * 8 + 4)?,
            ));
        }
        let table = optional + optional_size;
        let mut list = Vec::with_capacity(sections);
        for i in 0..sections {
            let s = slice(bytes, table + i * 40, 40)?;
            // Virtual size, virtual address, size of raw data, pointer to raw data.
            list.push((
                u32_at(s, 8)?,
                u32_at(s, 12)?,
                u32_at(s, 16)?,
                u32_at(s, 20)?,
            ));
        }
        Ok(Pe {
            bytes,
            image_base,
            directories,
            sections: list,
        })
    }

    /// The directory at `index` when it is present (non-zero address).
    fn directory(&self, index: usize) -> Option<(u32, u32)> {
        self.directories
            .get(index)
            .copied()
            .filter(|&(rva, size)| rva != 0 && size != 0)
    }

    /// The file offset of an address in the loaded image.
    fn offset(&self, rva: u32) -> Result<usize, String> {
        for &(virtual_size, address, raw_size, raw_at) in &self.sections {
            let span = virtual_size.max(raw_size);
            if rva >= address && rva - address < span {
                let inside = rva - address;
                if inside >= raw_size {
                    return Err(format!("address {rva:#x} has no bytes in the file"));
                }
                return Ok(raw_at as usize + inside as usize);
            }
        }
        Err(format!("address {rva:#x} is in no section"))
    }

    /// The zero-terminated ASCII string at an address.
    fn c_string(&self, rva: u32) -> Result<String, String> {
        let start = self.offset(rva)?;
        let rest = self
            .bytes
            .get(start..)
            .ok_or_else(|| String::from("a name points past the end of the file"))?;
        let end = rest
            .iter()
            .take(512)
            .position(|&b| b == 0)
            .ok_or_else(|| String::from("a name does not end"))?;
        Ok(String::from_utf8_lossy(&rest[..end]).into_owned())
    }
}

fn slice(bytes: &[u8], at: usize, len: usize) -> Result<&[u8], String> {
    at.checked_add(len)
        .and_then(|end| bytes.get(at..end))
        .ok_or_else(|| format!("the file ends before byte {}", at.saturating_add(len)))
}

fn u16_at(bytes: &[u8], at: usize) -> Result<u16, String> {
    let s = slice(bytes, at, 2)?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32, String> {
    let s = slice(bytes, at, 4)?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn u64_at(bytes: &[u8], at: usize) -> Result<u64, String> {
    let s = slice(bytes, at, 8)?;
    let mut b = [0u8; 8];
    b.copy_from_slice(s);
    Ok(u64::from_le_bytes(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal PE file with one section at address 0x1000 (file offset 0x200) holding an
    /// import table naming `normal` and a delay-import table naming `delayed`.
    fn build(pe32_plus: bool, normal: &[&str], delayed: &[&str], delayed_as_va: bool) -> Vec<u8> {
        let base: u64 = 0x1_4000_0000;
        let mut file = vec![0u8; 0x200];
        file[0..2].copy_from_slice(b"MZ");
        file[0x3C..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        file[0x40..0x44].copy_from_slice(b"PE\0\0");
        let coff = 0x44;
        file[coff + 2..coff + 4].copy_from_slice(&1u16.to_le_bytes());
        let optional_size: u16 = if pe32_plus { 240 } else { 224 };
        file[coff + 16..coff + 18].copy_from_slice(&optional_size.to_le_bytes());
        let opt = coff + 20;
        let (count_at, dirs_at) = if pe32_plus {
            file[opt..opt + 2].copy_from_slice(&0x20Bu16.to_le_bytes());
            file[opt + 24..opt + 32].copy_from_slice(&base.to_le_bytes());
            (opt + 108, opt + 112)
        } else {
            file[opt..opt + 2].copy_from_slice(&0x10Bu16.to_le_bytes());
            file[opt + 28..opt + 32].copy_from_slice(&(base as u32).to_le_bytes());
            (opt + 92, opt + 96)
        };
        file[count_at..count_at + 4].copy_from_slice(&16u32.to_le_bytes());
        // The section's contents: descriptors first, then the names.
        let mut data = vec![0u8; 0x400];
        let mut names_at = 0x200usize;
        let mut name = |data: &mut Vec<u8>, text: &str| -> u32 {
            let at = names_at;
            data[at..at + text.len()].copy_from_slice(text.as_bytes());
            names_at += text.len() + 1;
            0x1000 + at as u32
        };
        for (i, dll) in normal.iter().enumerate() {
            let rva = name(&mut data, dll);
            data[i * 20 + 12..i * 20 + 16].copy_from_slice(&rva.to_le_bytes());
        }
        let delay_at = 0x100;
        for (i, dll) in delayed.iter().enumerate() {
            let rva = name(&mut data, dll);
            let d = delay_at + i * 32;
            if delayed_as_va {
                let va = (base + u64::from(rva)) as u32;
                data[d + 4..d + 8].copy_from_slice(&va.to_le_bytes());
            } else {
                data[d..d + 4].copy_from_slice(&1u32.to_le_bytes());
                data[d + 4..d + 8].copy_from_slice(&rva.to_le_bytes());
            }
        }
        if !normal.is_empty() {
            file[dirs_at + 8..dirs_at + 12].copy_from_slice(&0x1000u32.to_le_bytes());
            file[dirs_at + 12..dirs_at + 16]
                .copy_from_slice(&(20 * (normal.len() as u32 + 1)).to_le_bytes());
        }
        if !delayed.is_empty() {
            file[dirs_at + 13 * 8..dirs_at + 13 * 8 + 4]
                .copy_from_slice(&(0x1000u32 + delay_at as u32).to_le_bytes());
            file[dirs_at + 13 * 8 + 4..dirs_at + 13 * 8 + 8].copy_from_slice(&64u32.to_le_bytes());
        }
        let section = opt + optional_size as usize;
        file[section..section + 6].copy_from_slice(b".idata");
        file[section + 8..section + 12].copy_from_slice(&0x400u32.to_le_bytes());
        file[section + 12..section + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        file[section + 16..section + 20].copy_from_slice(&0x400u32.to_le_bytes());
        file[section + 20..section + 24].copy_from_slice(&0x200u32.to_le_bytes());
        // A delay descriptor of base 0x1_4000_0000 + rva does not fit u32 for PE32+; use a
        // small base for the VA form there.
        file.extend_from_slice(&data);
        file
    }

    #[test]
    fn both_tables_are_read_in_a_64_bit_file() {
        let file = build(true, &["KERNEL32.dll", "USER32.dll"], &["dxgi.dll"], false);
        let imports = imports(&file).unwrap();
        assert_eq!(imports.normal, vec!["KERNEL32.dll", "USER32.dll"]);
        assert_eq!(imports.delayed, vec!["dxgi.dll"]);
        assert_eq!(imports.forbidden(), vec!["dxgi.dll"]);
    }

    #[test]
    fn a_32_bit_file_with_old_style_delay_addresses_is_read() {
        let mut file = build(false, &["d3d11.DLL"], &[], false);
        // Rebuild with a 32-bit image base small enough for the address form.
        let opt = 0x44 + 20;
        file[opt + 28..opt + 32].copy_from_slice(&0x0040_0000u32.to_le_bytes());
        let imports_found = imports(&file).unwrap();
        assert_eq!(imports_found.normal, vec!["d3d11.DLL"]);
        assert_eq!(
            imports_found.forbidden(),
            vec!["d3d11.DLL"],
            "case does not hide a name"
        );

        let mut va = build(false, &[], &["dcomp.dll"], false);
        // Turn the delay descriptor into the address form by hand.
        let d = 0x200 + 0x100;
        va[d..d + 4].copy_from_slice(&0u32.to_le_bytes());
        let rva = u32::from_le_bytes(va[d + 4..d + 8].try_into().unwrap());
        let base = 0x0040_0000u32;
        va[opt + 28..opt + 32].copy_from_slice(&base.to_le_bytes());
        va[d + 4..d + 8].copy_from_slice(&(base + rva).to_le_bytes());
        assert_eq!(imports(&va).unwrap().delayed, vec!["dcomp.dll"]);
    }

    #[test]
    fn a_clean_list_has_nothing_forbidden() {
        let file = build(
            true,
            &["KERNEL32.dll", "USER32.dll", "SHELL32.dll"],
            &[],
            true,
        );
        assert!(imports(&file).unwrap().forbidden().is_empty());
        assert_eq!(
            imports(&build(true, &[], &[], false)).unwrap(),
            Imports::default()
        );
    }

    #[test]
    fn nonsense_gives_a_reason_and_never_panics() {
        assert!(imports(&[]).is_err());
        assert!(imports(b"MZ").is_err());
        let mut file = build(true, &["a.dll"], &[], false);
        file[0x40] = b'X';
        assert!(imports(&file).unwrap_err().contains("PE signature"));
        let good = build(true, &["a.dll"], &["b.dll"], false);
        for cut in [0x40, 0x100, 0x1F0, 0x210, 0x400, 0x500] {
            let _ = imports(&good[..cut.min(good.len())]);
        }
        let mut lcg = 12345u64;
        for _ in 0..2_000 {
            let mut f = good.clone();
            lcg = lcg.wrapping_mul(6364136223846793005).wrapping_add(1);
            let at = (lcg >> 33) as usize % f.len();
            f[at] = (lcg >> 20) as u8;
            let _ = imports(&f);
        }
    }
}
