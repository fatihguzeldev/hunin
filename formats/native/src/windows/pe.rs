use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use uuid::Uuid;

fn dword(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap())
}

/// Read only headers in the loaded image. The debug directory contains both
/// a file offset and an RVA. A memory snapshot must use the latter.
pub fn loaded_pe(size: u32, mut read: impl FnMut(u32, &mut [u8]) -> Result<()>) -> Result<Value> {
    let mut bytes = |rva: u32, n: u32| -> Result<Vec<u8>> {
        ensure!(
            rva.checked_add(n).is_some_and(|end| end <= size),
            "PE header outside mapping"
        );
        let mut out = vec![0; n as usize];
        read(rva, &mut out)?;
        Ok(out)
    };
    let dos = bytes(0, 64)?;
    ensure!(&dos[..2] == b"MZ", "invalid DOS signature");
    let nt = dword(&dos, 60);
    let coff = bytes(nt, 24)?;
    ensure!(&coff[..4] == b"PE\0\0", "invalid PE signature");
    let machine = u16::from_le_bytes([coff[4], coff[5]]);
    let len = u16::from_le_bytes([coff[20], coff[21]]);
    ensure!((96..=4096).contains(&len), "invalid optional header size");
    let h = bytes(
        nt.checked_add(24).context("invalid NT header offset")?,
        len.into(),
    )?;
    let directories = match u16::from_le_bytes([h[0], h[1]]) {
        0x10b => 96,
        0x20b => 112,
        _ => bail!("unsupported PE optional header"),
    };
    ensure!(
        dword(&h, 56) == size && h.len() >= directories,
        "loaded PE image size mismatch"
    );
    let mut identity = json!({"machine":machine, "architecture":match machine {
        0x8664=>"x86_64",0x14c=>"x86",0xaa64=>"aarch64",0xa641=>"arm64ec",_=>"unknown"},
        "time_date_stamp":dword(&coff,8),"checksum":dword(&h,64),"image_size":size,"build":null});
    if dword(&h, directories - 4) <= 6 {
        return Ok(identity);
    }
    let debug = directories + 6 * 8;
    ensure!(h.len() >= debug + 8, "truncated PE data directories");
    let n = dword(&h, debug + 4);
    ensure!(
        n.is_multiple_of(28) && n <= 28 * 128,
        "invalid PE debug directory size"
    );
    if n == 0 {
        return Ok(identity);
    }
    let table = bytes(dword(&h, debug), n)?;
    for record in table
        .chunks_exact(28)
        .filter(|record| dword(record, 12) == 2)
    {
        let rva = dword(record, 20);
        ensure!(
            dword(record, 16) >= 24 && rva != 0,
            "invalid CodeView directory"
        );
        let data = bytes(rva, 24)?;
        if &data[..4] != b"RSDS" {
            continue;
        }
        let guid = Uuid::from_bytes_le(data[4..20].try_into().unwrap());
        let age = dword(&data, 20);
        ensure!(!guid.is_nil() && age > 0, "invalid CodeView signature");
        let id = format!("{guid}:{age}");
        ensure!(
            identity["build"].is_null() || identity["build"] == id,
            "conflicting CodeView records"
        );
        identity["build"] = json!(id);
    }
    Ok(identity)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Vec<u8> {
        let mut image = vec![0; 4096];
        image[..2].copy_from_slice(b"MZ");
        image[60] = 128;
        image[128..132].copy_from_slice(b"PE\0\0");
        image[132..134].copy_from_slice(&0x8664u16.to_le_bytes());
        image[148] = 240;
        let h = &mut image[152..];
        h[..2].copy_from_slice(&0x20bu16.to_le_bytes());
        h[56..60].copy_from_slice(&4096u32.to_le_bytes());
        h[108] = 16;
        h[160..164].copy_from_slice(&512u32.to_le_bytes());
        h[164] = 28;
        image[524] = 2;
        image[528] = 60;
        image[532..536].copy_from_slice(&640u32.to_le_bytes());
        image[640..644].copy_from_slice(b"RSDS");
        image[644..660].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
        image[660] = 4;
        image
    }

    fn parse(image: &[u8]) -> Result<Value> {
        loaded_pe(image.len() as u32, |offset, out| {
            let start = offset as usize;
            out.copy_from_slice(&image[start..start + out.len()]);
            Ok(())
        })
    }

    #[test]
    fn codeview_uses_loaded_rva_guid_byte_order_and_age() {
        let mut image = fixture();
        let first = parse(&image).unwrap();
        assert_eq!(first["build"], "04030201-0605-0807-090a-0b0c0d0e0f10:4");
        assert_eq!(first["architecture"], "x86_64");
        image[660] = 5;
        assert_ne!(parse(&image).unwrap()["build"], first["build"]);
        image[532..536].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse(&image).is_err());
    }

    #[test]
    fn stripped_images_have_no_inferred_build() {
        let mut image = fixture();
        image[152 + 164] = 0;
        assert!(parse(&image).unwrap()["build"].is_null());
        image[60..64].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse(&image).is_err());
    }
}
