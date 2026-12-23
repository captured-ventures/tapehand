//! `.vstpreset` files: a plugin's state as any VST3 host saves it. Layout (VST3 SDK,
//! `vstpresetfile.h`), little-endian: `VST3`, version i32, class id (32 characters), offset of
//! the chunk list i64; then the chunks; then the list: `List`, count i32, and per chunk its id
//! (4 characters), offset i64 and size i64. `Comp` is the processor's state, `Cont` the
//! controller's.

/// The states in a preset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preset<'a> {
    /// The class id of the plugin it was saved from, 32 hex digits.
    pub class: String,
    pub component: &'a [u8],
    pub controller: Option<&'a [u8]>,
}

fn i64_at(b: &[u8], at: usize) -> Option<usize> {
    let v = i64::from_le_bytes(b.get(at..at.checked_add(8)?)?.try_into().ok()?);
    usize::try_from(v).ok()
}

/// Read a preset file.
pub fn parse(b: &[u8]) -> Result<Preset<'_>, String> {
    if b.get(..4) != Some(b"VST3") { return Err("it is not a VST3 preset (.vstpreset)".into()); }
    let broken = || "the preset file is damaged".to_string();
    let class = std::str::from_utf8(b.get(8..40).ok_or_else(broken)?).map_err(|_| broken())?.to_ascii_uppercase();
    if !crate::is_class_id(&class) { return Err(broken()); }
    let list = i64_at(b, 40).ok_or_else(broken)?;
    if b.get(list..).and_then(|l| l.get(..4)) != Some(b"List") { return Err(broken()); }
    let count = u32::from_le_bytes(b.get(list + 4..list + 8).ok_or_else(broken)?.try_into().map_err(|_| broken())?);
    let chunk = |want: &[u8; 4]| -> Result<Option<&[u8]>, String> {
        for i in 0..count.min(128) as usize {
            let at = list + 8 + i * 20;
            if b.get(at..at + 4).ok_or_else(broken)? != want { continue; }
            let (from, len) = (i64_at(b, at + 4).ok_or_else(broken)?, i64_at(b, at + 12).ok_or_else(broken)?);
            return Ok(Some(b.get(from..from.checked_add(len).ok_or_else(broken)?).ok_or_else(broken)?));
        }
        Ok(None)
    };
    Ok(Preset { class, component: chunk(b"Comp")?.ok_or("the preset has no plugin state in it")?, controller: chunk(b"Cont")? })
}

/// Write a preset file.
pub fn write(class: &str, component: &[u8], controller: Option<&[u8]>) -> Vec<u8> {
    let mut b = b"VST3\x01\0\0\0".to_vec();
    b.extend_from_slice(class.as_bytes());
    let chunks: Vec<(&[u8; 4], &[u8])> = std::iter::once((b"Comp", component)).chain(controller.map(|c| (b"Cont", c))).collect();
    let list = 48 + chunks.iter().map(|(_, d)| d.len()).sum::<usize>();
    b.extend_from_slice(&(list as i64).to_le_bytes());
    let mut at = Vec::new();
    for (id, d) in &chunks {
        at.push((id, b.len(), d.len()));
        b.extend_from_slice(d);
    }
    b.extend_from_slice(b"List");
    b.extend_from_slice(&(chunks.len() as i32).to_le_bytes());
    for (id, from, len) in at {
        b.extend_from_slice(*id);
        b.extend_from_slice(&(from as i64).to_le_bytes());
        b.extend_from_slice(&(len as i64).to_le_bytes());
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0123456789ABCDEF0123456789ABCDEF";

    #[test]
    fn round_trip() {
        let f = write(ID, b"processor", Some(b"controller"));
        assert_eq!(parse(&f).unwrap(), Preset { class: ID.into(), component: b"processor", controller: Some(b"controller") });
        let f = write(ID, b"", None);
        assert_eq!(parse(&f).unwrap(), Preset { class: ID.into(), component: b"", controller: None });
    }

    /// No length or offset in a damaged file may cause a panic.
    #[test]
    fn damage_is_an_error() {
        assert!(parse(b"RIFFxxxx").unwrap_err().contains("not a VST3 preset"));
        let f = write(ID, &[7; 100], Some(&[8; 30]));
        for n in 0..f.len() { assert!(parse(&f[..n]).is_err(), "cut at {n}"); }
        for i in 0..f.len() {
            for v in [0, 0x7f, 0x80, 0xff] {
                let mut g = f.clone();
                g[i] = v;
                let _ = parse(&g);
            }
        }
    }
}
