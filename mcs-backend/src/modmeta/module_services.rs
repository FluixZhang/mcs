//! Bounded JVMS Module-attribute inspection. No class loading or execution.
const LANGUAGE_SERVICES: [&[u8]; 2] = [b"net/neoforged/neoforgespi/language/IModLanguageLoader", b"net/minecraftforge/forgespi/language/IModLanguageProvider"];

struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], ()> {
        let value = self.0.get(..len).ok_or(())?;
        self.0 = &self.0[len..];
        Ok(value)
    }
    fn u8(&mut self) -> Result<u8, ()> { Ok(self.take(1)?[0]) }
    fn u16(&mut self) -> Result<u16, ()> { Ok(u16::from_be_bytes(self.take(2)?.try_into().map_err(|_| ())?)) }
    fn u32(&mut self) -> Result<u32, ()> { Ok(u32::from_be_bytes(self.take(4)?.try_into().map_err(|_| ())?)) }
}
#[derive(Clone, Copy)]
enum Constant<'a> { Utf8(&'a [u8]), Class(u16), Module(u16), Package(u16), Other }
fn utf8<'a>(pool: &[Constant<'a>], index: u16) -> Result<&'a [u8], ()> {
    match pool.get(index as usize) { Some(Constant::Utf8(value)) => Ok(value), _ => Err(()) }
}
fn class<'a>(pool: &[Constant<'a>], index: u16) -> Result<&'a [u8], ()> {
    match pool.get(index as usize) { Some(Constant::Class(name)) => utf8(pool, *name), _ => Err(()) }
}
fn module(pool: &[Constant<'_>], index: u16) -> Result<(), ()> {
    match pool.get(index as usize) { Some(Constant::Module(name)) => { utf8(pool, *name)?; Ok(()) }, _ => Err(()) }
}
fn package(pool: &[Constant<'_>], index: u16) -> Result<(), ()> {
    match pool.get(index as usize) { Some(Constant::Package(name)) => { utf8(pool, *name)?; Ok(()) }, _ => Err(()) }
}
fn optional_version(pool: &[Constant<'_>], index: u16) -> Result<(), ()> {
    if index != 0 { utf8(pool, index)?; }
    Ok(())
}
fn provides_language(bytes: &[u8], pool: &[Constant<'_>]) -> Result<bool, ()> {
    let mut r = Reader(bytes);
    module(pool, r.u16()?)?;
    r.u16()?; optional_version(pool, r.u16()?)?;
    for _ in 0..r.u16()? { module(pool, r.u16()?)?; r.u16()?; optional_version(pool, r.u16()?)?; }
    for _ in 0..2 { // exports and opens
        for _ in 0..r.u16()? {
            package(pool, r.u16()?)?; r.u16()?;
            for _ in 0..r.u16()? { module(pool, r.u16()?)?; }
        }
    }
    for _ in 0..r.u16()? { class(pool, r.u16()?)?; } // uses is NOT provides
    let mut found = false;
    for _ in 0..r.u16()? {
        let service = class(pool, r.u16()?)?;
        let count = r.u16()?;
        if count == 0 { return Err(()); }
        for _ in 0..count { class(pool, r.u16()?)?; }
        found |= LANGUAGE_SERVICES.contains(&service);
    }
    if !r.0.is_empty() { return Err(()); }
    Ok(found)
}

/// Err means undecidable/malformed, not absence of a provider.
pub(super) fn language_provider(bytes: &[u8]) -> Result<bool, ()> {
    if bytes.len() > 64 * 1024 { return Err(()); }
    let mut r = Reader(bytes);
    if r.u32()? != 0xcafebabe { return Err(()); }
    r.u16()?;
    if !(53..=69).contains(&r.u16()?) { return Err(()); }
    let count = r.u16()? as usize;
    if count == 0 || count > 4096 { return Err(()); }
    let mut pool = vec![Constant::Other];
    while pool.len() < count {
        let constant = match r.u8()? {
            1 => { let len = r.u16()? as usize; Constant::Utf8(r.take(len)?) }
            7 => Constant::Class(r.u16()?),
            19 => Constant::Module(r.u16()?),
            20 => Constant::Package(r.u16()?),
            3 | 4 | 9 | 10 | 11 | 12 | 17 | 18 => { r.take(4)?; Constant::Other }
            5 | 6 => { r.take(8)?; pool.push(Constant::Other); Constant::Other }
            8 | 16 => { r.take(2)?; Constant::Other }
            15 => { r.take(3)?; Constant::Other }
            _ => return Err(()),
        };
        pool.push(constant);
    }
    if pool.len() != count || r.u16()? != 0x8000 || class(&pool, r.u16()?)? != b"module-info" || r.u16()? != 0 { return Err(()); }
    // A module descriptor has no interfaces, fields or methods.
    if r.u16()? != 0 || r.u16()? != 0 || r.u16()? != 0 { return Err(()); }
    let attrs = r.u16()?;
    if attrs > 128 { return Err(()); }
    let mut found = None;
    for _ in 0..attrs {
        let name = utf8(&pool, r.u16()?)?;
        let len = r.u32()? as usize;
        let value = r.take(len)?;
        if name == b"Module" {
            if found.is_some() { return Err(()); }
            found = Some(provides_language(value, &pool)?);
        }
    }
    if !r.0.is_empty() { return Err(()); }
    found.ok_or(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn descriptor(service: &[u8], provides: bool) -> Vec<u8> {
        fn u16(out: &mut Vec<u8>, value: u16) { out.extend(value.to_be_bytes()); }
        fn text(out: &mut Vec<u8>, value: &[u8]) { out.push(1); u16(out, value.len() as u16); out.extend(value); }
        let mut out = 0xcafebabeu32.to_be_bytes().to_vec();
        u16(&mut out, 0); u16(&mut out, 65); u16(&mut out, 10);
        text(&mut out, b"module-info"); out.push(7); u16(&mut out, 1); // class #2
        text(&mut out, b"fixture"); out.push(19); u16(&mut out, 3); // module #4
        text(&mut out, b"Module"); // attribute #5
        text(&mut out, service); out.push(7); u16(&mut out, 6); // service #7
        text(&mut out, b"fixture/Provider"); out.push(7); u16(&mut out, 8); // provider #9
        for n in [0x8000, 2, 0, 0, 0, 0, 1, 5] { u16(&mut out, n); }
        let words: Vec<u16> = if provides { vec![4, 0, 0, 0, 0, 0, 0, 1, 7, 1, 9] }
            else { vec![4, 0, 0, 0, 0, 0, 1, 7, 0] };
        out.extend(((words.len() * 2) as u32).to_be_bytes());
        for n in words { u16(&mut out, n); }
        out
    }
    #[test]
    fn module_provides_is_distinct_from_uses_and_ordinary_services() {
        assert_eq!(language_provider(&descriptor(LANGUAGE_SERVICES[0], true)), Ok(true));
        assert_eq!(language_provider(&descriptor(LANGUAGE_SERVICES[1], true)), Ok(true));
        assert_eq!(language_provider(&descriptor(LANGUAGE_SERVICES[0], false)), Ok(false));
        assert_eq!(language_provider(&descriptor(b"java/util/spi/ToolProvider", true)), Ok(false));
        assert_eq!(language_provider(b"not a class"), Err(()));
        let mut truncated = descriptor(LANGUAGE_SERVICES[0], true); truncated.pop();
        assert_eq!(language_provider(&truncated), Err(()));
        assert_eq!(language_provider(&vec![0; 65537]), Err(()));
    }
    #[test]
    fn named_language_providers_in_root_and_nested_library_facts_are_detected_without_services_files() {
        use std::io::{Cursor, Write};
        fn jar(entries: &[(&str, &[u8])]) -> Vec<u8> {
            let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
            for (name, bytes) in entries { zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap(); zip.write_all(bytes).unwrap(); }
            zip.finish().unwrap().into_inner()
        }
        for provides in [false, true] {
            let module = descriptor(LANGUAGE_SERVICES[0], provides);
            let child = jar(&[("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\nFMLModType: LIBRARY\n\n"), ("module-info.class", &module)]);
            let temp = tempfile::tempdir().unwrap(); let path = temp.path().join("provider.jar");
            std::fs::write(&path, &child).unwrap();
            let loader = Some(crate::modpack::ModLoaderType::NeoForge);
            let metadata = crate::modmeta::read_mod_metadata_for_loader(&path, loader);
            assert!(metadata.server_facts_complete);
            assert_eq!(metadata.server_has_language_providers, provides);
            let root = jar(&[("META-INF/neoforge.mods.toml", b"modLoader=\"javafml\"\nloaderVersion=\"[2,)\"\n[[mods]]\nmodId=\"parent\"\nversion=\"1\"\n"),
                ("META-INF/jarjar/metadata.json", br#"{"jars":[{"path":"child.jar"}]}"#), ("child.jar", &child)]);
            std::fs::write(&path, root).unwrap();
            let metadata = crate::modmeta::read_mod_metadata_for_loader(&path, loader);
            assert!(metadata.server_facts_complete);
            assert_eq!(metadata.server_has_language_providers, provides);
        }
    }
}
