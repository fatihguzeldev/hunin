//! Mach-O file offsets are relative to the selected architecture slice.
//! Verify the table against each embedded header before using UUIDs or DWARF.
use super::*;
use object::{
    Architecture, FileKind,
    read::macho::{FatArch, FatHeader, MachHeader, MachOFatFile32, MachOFatFile64},
};

pub struct Slice<'a> {
    pub bytes: &'a [u8],
    pub arch: Architecture,
    pub filetype: u32,
    pub uuid: [u8; 16],
    container: Option<(u64, String)>,
}

impl Slice<'_> {
    pub fn symbols(&self) -> Result<Symbols> {
        let mut symbols = Symbols::macho(self.bytes)?;
        if let Some((offset, digest)) = &self.container {
            symbols.slice = Some(json!({
                "offset":offset, "size":self.bytes.len(), "sha256":symbols.sha256
            }));
            symbols.sha256 = digest.clone();
        }
        Ok(symbols)
    }
}

fn thin(bytes: &[u8], declared: Option<(u32, u32)>) -> Result<Option<Slice<'_>>> {
    let file = object::File::parse(bytes)?;
    let ((cpu, subtype, filetype), mut commands) = match &file {
        object::File::MachO32(f) => (
            header(f.macho_header(), f.endian()),
            f.macho_load_commands()?,
        ),
        object::File::MachO64(f) => (
            header(f.macho_header(), f.endian()),
            f.macho_load_commands()?,
        ),
        _ => anyhow::bail!("expected Mach-O slice"),
    };
    ensure!(
        declared.is_none_or(|pair| pair == (cpu, subtype)),
        "Mach-O slice architecture differs from its table"
    );
    let wide = cpu & (object::macho::CPU_ARCH_ABI64 | object::macho::CPU_ARCH_ABI64_32) != 0;
    ensure!(file.is_64() == wide, "inconsistent Mach-O header width");
    // Object::mach_uuid returns the first LC_UUID, even when it conflicts
    // with another command in the same image.
    let mut uuid = None;
    while let Some(command) = commands.next()? {
        if let Some(id) = command.uuid()? {
            ensure!(uuid.is_none() && id.uuid != [0; 16], "invalid Mach-O UUID");
            uuid = Some(id.uuid);
        }
    }
    if filetype == object::macho::MH_OBJECT {
        return Ok(None);
    }
    Ok(Some(Slice {
        bytes,
        arch: file.architecture(),
        filetype,
        uuid: uuid.context("missing Mach-O UUID")?,
        container: None,
    }))
}

fn header<T: MachHeader>(h: &T, endian: T::Endian) -> (u32, u32, u32) {
    (h.cputype(endian), h.cpusubtype(endian), h.filetype(endian))
}

fn universal<'a, A: FatArch>(bytes: &'a [u8], arches: &[A]) -> Result<Vec<Slice<'a>>> {
    ensure!((1..=8).contains(&arches.len()), "Mach-O slice count limit");
    let table = (size_of::<FatHeader>() + size_of_val(arches)) as u64;
    let mut ranges = Vec::new();
    let mut slices = Vec::<Slice>::new();
    let digest = format!("{:x}", Sha256::digest(bytes));
    for (i, arch) in arches.iter().enumerate() {
        let (start, size) = arch.file_range();
        let end = start.checked_add(size).context("Mach-O slice overflow")?;
        ensure!(
            size > 0
                && start >= table
                && end <= bytes.len() as u64
                && start.trailing_zeros() >= arch.align()
                && ranges.iter().all(|&(lo, hi)| start >= hi || end <= lo),
            "invalid or overlapping Mach-O slices"
        );
        ranges.push((start, end));
        ensure!(
            arches[..i]
                .iter()
                .all(|prior| prior.architecture() != arch.architecture()),
            "ambiguous Mach-O architecture"
        );
        let Some(mut slice) = thin(arch.data(bytes)?, Some((arch.cputype(), arch.cpusubtype())))?
        else {
            continue;
        };
        ensure!(
            slices.iter().all(|s| s.uuid != slice.uuid),
            "ambiguous Mach-O UUID"
        );
        slice.container = Some((start, digest.clone()));
        slices.push(slice);
    }
    ensure!(
        slices.is_empty() || slices.len() == arches.len(),
        "mixed Mach-O objects and images"
    );
    Ok(slices)
}

/// A reviewed input consisting solely of relocatable objects has no loaded
/// images. Still check every embedded header and the entire slice table.
pub fn image_slices(bytes: &[u8]) -> Result<Vec<Slice<'_>>> {
    ensure!(bytes.len() <= 64 << 20, "native file exceeds 64 MiB");
    match FileKind::parse(bytes)? {
        FileKind::MachOFat32 => universal(bytes, MachOFatFile32::parse(bytes)?.arches()),
        FileKind::MachOFat64 => universal(bytes, MachOFatFile64::parse(bytes)?.arches()),
        _ => Ok(thin(bytes, None)?.into_iter().collect()),
    }
}

pub fn slices(bytes: &[u8]) -> Result<Vec<Slice<'_>>> {
    let images = image_slices(bytes)?;
    ensure!(!images.is_empty(), "expected a Mach-O image");
    Ok(images)
}

#[cfg(test)]
mod tests {
    use super::*;
    use object::macho::*;

    // Two tiny MH_DSYM headers with LC_UUID, no code or symbol data.
    fn fixture(wide: bool) -> Vec<u8> {
        let mut data = vec![0; 192];
        let mut put = |i: usize, n: u32, be: bool| {
            let encoded = if be { n.to_be_bytes() } else { n.to_le_bytes() };
            data[i..i + 4].copy_from_slice(&encoded);
        };
        put(0, if wide { FAT_MAGIC_64 } else { FAT_MAGIC }, true);
        put(4, 2, true);
        for (i, cpu) in [CPU_TYPE_ARM64, CPU_TYPE_X86_64].into_iter().enumerate() {
            let start = 80 + i * 56;
            let index = 8 + i * if wide { 32 } else { 20 };
            put(index, cpu, true);
            put(index + if wide { 12 } else { 8 }, start as u32, true);
            put(index + if wide { 20 } else { 12 }, 56, true);
            for (j, word) in [MH_MAGIC_64, cpu, 0, MH_DSYM, 1, 24, 0, 0, LC_UUID, 24, cpu]
                .into_iter()
                .enumerate()
            {
                put(start + 4 * j, word, false);
            }
        }
        data
    }

    #[test]
    fn skip_only_verified_relocatable_inputs() {
        for wide in [true, false] {
            let mut bytes = fixture(wide);
            for start in [80, 136] {
                bytes[start + 16..start + 24].fill(0); // no LC_UUID
                assert!(image_slices(&bytes).is_err());
                bytes[start + 12..start + 16].copy_from_slice(&MH_OBJECT.to_le_bytes());
                assert!(image_slices(&bytes[start..start + 56]).unwrap().is_empty());
                if start == 80 {
                    assert!(image_slices(&bytes).is_err());
                }
            }
            assert!(image_slices(&bytes).unwrap().is_empty());
            assert!(slices(&bytes).is_err());
            bytes[8..12].copy_from_slice(&CPU_TYPE_X86_64.to_be_bytes());
            assert!(image_slices(&bytes).is_err());
        }
    }

    #[test]
    fn slice_table_must_agree_with_disjoint_unique_images() {
        for wide in [true, false] {
            let bytes = fixture(wide);
            let images = slices(&bytes).unwrap();
            assert_eq!(images.len(), 2);
            assert_eq!(images[1].arch, Architecture::X86_64);
            assert_eq!(images[0].bytes.len(), 56);
            let symbols = images[0].symbols().unwrap();
            assert_eq!(symbols.sha256, format!("{:x}", Sha256::digest(&bytes)));
            assert!(slices(&bytes[..bytes.len() - 1]).is_err());
            let mut lied = bytes.clone();
            lied[8..12].copy_from_slice(&CPU_TYPE_X86_64.to_be_bytes());
            assert!(slices(&lied).is_err());
            let mut reused = bytes.clone();
            reused.copy_within(80 + 40..80 + 56, 136 + 40);
            assert!(slices(&reused).is_err());
            let mut nil = bytes.clone();
            nil[80 + 40..80 + 56].fill(0);
            assert!(slices(&nil).is_err());
            let mut conflict = images[0].bytes.to_vec();
            conflict[16..20].copy_from_slice(&2u32.to_le_bytes());
            conflict[20..24].copy_from_slice(&48u32.to_le_bytes());
            conflict.extend_from_slice(&images[1].bytes[32..]);
            assert!(slices(&conflict).is_err());
            let mut duplicate = bytes.clone();
            duplicate[8..12].copy_from_slice(&CPU_TYPE_X86_64.to_be_bytes());
            duplicate[84..88].copy_from_slice(&CPU_TYPE_X86_64.to_le_bytes());
            assert!(slices(&duplicate).is_err());
            let mut overlap = bytes;
            let at = if wide { 52 } else { 36 };
            overlap[at..at + 4].copy_from_slice(&80u32.to_be_bytes());
            assert!(slices(&overlap).is_err());
        }
    }
}
