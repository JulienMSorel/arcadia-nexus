//! Reading and writing `shares.toml` in the agent data folder. The text
//! format and its upgrades are `nexus_core::files::parse_shares`; locking
//! the file down (ACL) and the screen to edit it are P3-03's.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use nexus_core::files::{parse_shares, SharesConfig, SharesLoaded};

/// File name inside the agent data folder.
pub const FILE_NAME: &str = "shares.toml";

/// `<data dir>/shares.toml`.
pub fn path_in(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE_NAME)
}

/// Reads `shares.toml`, upgrading it in memory. A missing file is an empty
/// list at the current version (nothing to save). If the upgrade changed
/// something, the file is rewritten at once (CLAUDE.md rule 5), unless
/// entries were left out (`dropped`): then it stays as it is, so nothing
/// Greg wrote is lost before he sees it.
pub fn load(path: &Path) -> io::Result<SharesLoaded> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(SharesLoaded {
                config: SharesConfig::default(),
                from_version: nexus_core::files::SHARES_DEFAULTS_VERSION,
                reset: Vec::new(),
                dropped: Vec::new(),
            })
        }
        Err(e) => return Err(e),
    };
    let loaded = parse_shares(&text).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if loaded.needs_save() && loaded.dropped.is_empty() {
        save(path, &loaded.config)?;
    }
    Ok(loaded)
}

/// Writes `shares.toml` atomically (a temporary file next to it, then a
/// rename over the old one).
pub fn save(path: &Path, config: &SharesConfig) -> io::Result<()> {
    let text = config.to_toml().map_err(io::Error::other)?;
    let tmp = path.with_extension("toml.tmp");
    fs::write(&tmp, text)?;
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::files::{Share, SHARES_DEFAULTS_VERSION};

    #[test]
    fn missing_file_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let loaded = load(&path_in(dir.path())).unwrap();
        assert!(loaded.config.shares.is_empty());
        assert!(!path_in(dir.path()).exists(), "nothing written");
    }

    #[test]
    fn old_file_is_upgraded_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        fs::write(
            &path,
            "[[shares]]\nid = \"fotos\"\npath = \"D:\\\\Fotos\"\n",
        )
        .unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.from_version, 0);
        assert!(loaded.config.shares[0].read_only);
        let again = load(&path).unwrap();
        assert_eq!(again.from_version, SHARES_DEFAULTS_VERSION);
        assert_eq!(again.config, loaded.config);
    }

    #[test]
    fn a_file_with_unusable_entries_is_not_rewritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let text = "[[shares]]\nid = \"Bad Id\"\npath = \"D:/x\"\n";
        fs::write(&path, text).unwrap();
        assert_eq!(load(&path).unwrap().dropped.len(), 1);
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn save_and_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = path_in(dir.path());
        let mut config = SharesConfig::default();
        config.shares.push(Share::new("a", "A", "C:\\A"));
        save(&path, &config).unwrap();
        assert_eq!(load(&path).unwrap().config, config);
        fs::write(&path, "not [ toml").unwrap();
        assert_eq!(load(&path).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }
}
