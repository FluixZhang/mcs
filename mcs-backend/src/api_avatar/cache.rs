//! Fixed-size direct-mapped cache; a collision evicts, never aliases. Store
//! only raw face pixels so a modified disk file cannot inject browser content.
use super::{Avatar, Failure, PIXELS};
use crate::{
    instance::manager::{open_directory_nofollow, open_relative, require_single_link_regular},
    messages::directory,
};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Read, Write},
    os::fd::AsRawFd,
    path::Path,
    time::Duration,
};
pub(super) fn slot(id: &str) -> u8 {
    Sha256::digest(id.as_bytes())[0]
}
pub(super) fn open(root: &Path) -> io::Result<File> {
    directory(
        &directory(&open_directory_nofollow(root)?, ".mcs", true)?,
        "avatars",
        true,
    )
}
pub(super) fn load(dir: &File, slot: u8, id: &str) -> io::Result<Option<Avatar>> {
    let f = match open_relative(dir, OsStr::new(&format!("{slot:02x}")), libc::O_RDONLY) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    require_single_link_regular(&f)?;
    let Ok(age) = f.metadata()?.modified()?.elapsed() else {
        return Ok(None);
    };
    let mut b = Vec::new();
    f.take((34 + PIXELS) as u64).read_to_end(&mut b)?;
    if b.get(..32) != Some(id.as_bytes()) {
        return Ok(None);
    }
    let result = match &b[32..] {
        [0, p @ ..] if p.len() == PIXELS => Ok(p.try_into().unwrap()),
        [1] => Err(Failure::Missing),
        [2] => Err(Failure::Unavailable),
        _ => return Ok(None),
    };
    let ttl = match result {
        Ok(_) => 86400,
        _ => 300,
    };
    Ok((age < Duration::from_secs(ttl)).then_some(result))
}
pub(super) fn save(dir: &File, slot: u8, id: &str, avatar: &Avatar) -> io::Result<()> {
    let pinned = format!("/proc/self/fd/{}", dir.as_raw_fd());
    let mut tmp = tempfile::NamedTempFile::new_in(&pinned)?;
    tmp.write_all(id.as_bytes())?;
    match avatar {
        Ok(p) => {
            tmp.write_all(&[0])?;
            tmp.write_all(p)?
        }
        Err(Failure::Missing) => tmp.write_all(&[1])?,
        Err(Failure::Unavailable) => tmp.write_all(&[2])?,
    };
    tmp.persist(Path::new(&pinned).join(format!("{slot:02x}")))?;
    Ok(())
}
