//! Opening a provider can migrate legacy blobs. Pick a single save
//! root at startup without opening any of the providers.
use anyhow::Result;
use larp_hle::modules::xuser::XUID;
use std::path::{Path, PathBuf};
use std::{fs, io};

pub const TITLE: u32 = 0x7952_987A;

pub fn directory(data: &Path, title: u32) -> Result<PathBuf> {
    let legacy = data.join(format!("{title:08X}")).join("saves");
    if title != TITLE || std::env::var_os("LARP_DATA_DIR").is_some_and(|p| !p.is_empty()) {
        return Ok(legacy);
    }
    let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|p| !p.is_empty()) else {
        return Ok(legacy);
    };
    let portable = std::env::current_exe()?.with_file_name("saves");
    let default = PathBuf::from(local).join("dagorhir").join("saves");
    let path = choose(&portable, &default, &legacy)?;
    larp_core::ensure_outside_repo(path)?;
    Ok(path.to_owned())
}

fn choose<'a>(portable: &'a Path, default: &'a Path, legacy: &'a Path) -> io::Result<&'a Path> {
    for root in [portable, default, legacy] {
        let user = root.join(format!("{XUID:016X}"));
        if user.try_exists()? && populated(&user, 0)? {
            return Ok(root);
        }
    }
    Ok(if portable.is_dir() { portable } else { default })
}

// User / service / container / vN / manifest or version.pack.
// Legacy containers have plain, encoded blob files instead.
fn populated(dir: &Path, depth: u8) -> io::Result<bool> {
    let legacy = depth == 2
        && dir
            .file_name()
            .is_some_and(|n| !n.to_string_lossy().contains('~'));
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let version = name
            .strip_prefix('v')
            .is_some_and(|v| !v.starts_with('0') && v.parse::<u64>().is_ok());
        if kind.is_dir()
            && !name.contains('.')
            && (depth < 2 || depth == 2 && version)
            && populated(&entry.path(), depth + 1)?
        {
            return Ok(true);
        }
        if kind.is_file()
            && (depth == 3 && matches!(&*name, "manifest" | "version.pack")
                || legacy && !name.contains('.'))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_folders_do_not_mask_an_existing_profile() -> io::Result<()> {
        let root = std::env::temp_dir().join(format!("dagorhir-saves-{}", std::process::id()));
        fs::create_dir(&root)?;
        let [portable, default, old] = ["portable", "default", "old"].map(|n| root.join(n));
        let selected = || choose(&portable, &default, &old);
        let put = |base: &Path, file: &str| -> io::Result<()> {
            let path = base.join(format!("{XUID:016X}/service")).join(file);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, b"test")
        };
        assert_eq!(selected()?, default);
        fs::create_dir(&portable)?;
        assert_eq!(selected()?, portable);
        put(&old, "slot/blob")?;
        put(&portable, "slot~abc/v1.new/manifest")?;
        assert_eq!(selected()?, old);
        put(&default, "slot~abc/v1/version.pack")?;
        assert_eq!(selected()?, default);
        put(&portable, "slot~abc/v2/manifest")?;
        assert_eq!(selected()?, portable);
        fs::remove_dir_all(root)
    }
}
